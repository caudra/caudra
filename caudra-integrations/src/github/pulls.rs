//! Pull requests, read.

use std::num::NonZeroUsize;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use lru::LruCache;
use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use url::Url;

use super::GitHub;
use super::api::{Api, Raw};
use super::branches::waiting_checks;
use super::queries::{BLOB_SIZES, COMMENTS, DETAIL, Document, LIST, REVIEWS, THREADS};
use super::search;
use super::wire::{
    BaseRef, BlobSize, BlobSizes, CheckRun, CheckRuns, CombinedStatus, CommitState, CommitStatus,
    Comparison, Conversation, DetailRepository, Nodes, Permission, Pull, PullFile, PullRequestOf,
    PullRequests, RepositoryData, RestRepository, ReviewThreads, Reviews, ThreadNode, reactions,
};
use crate::IntegrationError;
use crate::change_requests::ChangeRequests;
use crate::connection::Connection;
use crate::model::{
    ChangeRequest, ChangeRequestDetail, ChangeRequestRef, ChangeRequestState, ChangeStats,
    ChangedFile, ChangedFiles, Check, CheckConclusion, CheckStatus, CheckoutSource, Checks,
    CloneUrls, FileRevisions, FileStatus, ListQuery, Page, Participant, Permissions, Person,
    RepoRef, Repository, Review, ReviewState, ReviewVerdict, Reviewer, ReviewerOutcome,
    SearchQuery, SearchResult, Side, StateFilter, Thread, Viewer,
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
/// Where GitHub keeps every pull request's head in the base repository.
const PULL_REFS: &str = "refs/pull/";
const PULL_HEAD_SUFFIX: &str = "/head";
const REVISION_BYTES: usize = 20;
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

/// A pull request with the ref its head is kept under in the base
/// repository, which `compare` measures against.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct HeadVariables<'a> {
    owner: &'a str,
    name: &'a str,
    number: u64,
    pull_head: String,
}

impl<'a> HeadVariables<'a> {
    pub(super) fn of(change: &'a ChangeRequestRef) -> Result<Self, IntegrationError> {
        let (owner, name) = owner_and_name(&change.repo)?;
        Ok(Self {
            owner,
            name,
            number: change.number,
            pull_head: pull_head(change.number),
        })
    }
}

/// One side of a changed file.
enum Fetched {
    Absent,
    Text(String),
    /// Its size in bytes.
    Binary(u64),
    TooLarge,
}

impl Fetched {
    fn size(&self) -> Option<u64> {
        match self {
            Self::Text(text) => Some(text.len() as u64),
            Self::Binary(size) => Some(*size),
            Self::Absent | Self::TooLarge => None,
        }
    }
}

/// Where one side of a changed file is: the path it has at a commit.
pub(super) struct Revision {
    path: String,
    commit: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BlobSizeVariables<'a> {
    owner: &'a str,
    name: &'a str,
    old: Option<String>,
    new: Option<String>,
    with_old: bool,
    with_new: bool,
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
            clone_urls: found.clone_url.map(|https| CloneUrls {
                https,
                ssh: found.ssh_url,
            }),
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
        let data: RepositoryData<DetailRepository> =
            api.query(&DETAIL, &HeadVariables::of(change)?)?;
        let repository = data.repository.ok_or_else(|| not_found(change))?;
        let detail = repository.pull_request.ok_or_else(|| not_found(change))?;
        let permission = repository.viewer_permission;
        let writes = permission.as_ref().is_some_and(Permission::writes);
        let triages = writes || permission == Some(Permission::Triage);
        let comments_list = all_pages(detail.conversation, MAX_CONNECTION_PAGES, |after| {
            Ok(pull_query::<Conversation>(&api, &COMMENTS, change, Some(after))?.conversation)
        })?;
        let reviews: Vec<Review> = all_pages(detail.reviews, MAX_CONNECTION_PAGES, |after| {
            Ok(pull_query::<Reviews>(&api, &REVIEWS, change, Some(after))?.reviews)
        })?
        .into_iter()
        .map(Into::into)
        .collect();
        let comment = !detail.locked || writes;
        let summary = ChangeRequest::from(detail.summary);
        let requested = detail
            .review_requests
            .map(|requests| requests.nodes)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|request| request.requested_reviewer?.participant())
            .collect();
        let reviewers = reviewers(summary.author.as_ref(), &reviews, requested);
        let merged_or_closed = summary.state != ChangeRequestState::Open;
        Ok(ChangeRequestDetail {
            summary,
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
                can_update_branch: detail.viewer_can_update_branch,
                can_delete_branch: detail
                    .head_repository
                    .and_then(|head| head.viewer_permission)
                    .as_ref()
                    .is_some_and(Permission::writes),
                can_approve_workflows: writes && detail.is_cross_repository && !merged_or_closed,
                is_author: detail.viewer_did_author,
            },
            reactions: reactions(detail.reaction_groups),
            reviewers,
            auto_merge: detail.auto_merge_request.map(Into::into),
            auto_merge_allowed: repository.merge.auto_merge_allowed.unwrap_or(false),
            merge_queue: detail.is_merge_queue_enabled,
            behind_by: BaseRef::behind_by(detail.base_ref),
            merge_methods: repository.merge.methods(),
            verdicts: detail
                .viewer_did_author
                .then(|| vec![ReviewVerdict::Comment]),
            comments_list: comments_list.into_iter().map(Into::into).collect(),
            reviews,
        })
    }

    fn checks(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
    ) -> Result<Checks, IntegrationError> {
        let api = Api::new(connection)?;
        let (owner, name) = owner_and_name(&change.repo)?;
        let pull = pull(&api, change)?;
        let sha = &pull.head.sha;
        let mut checks = Vec::new();
        for page in 1..=MAX_CHECK_PAGES {
            let page = page.to_string();
            let runs: CheckRuns = api.get(
                &[REPOS, owner, name, COMMITS, sha, CHECK_RUNS],
                &[(PER_PAGE, PAGE_SIZE_TEXT), (PAGE, &page)],
            )?;
            let full = runs.check_runs.len() == PAGE_SIZE;
            checks.extend(runs.check_runs.into_iter().map(run_check));
            if !full || checks.len() as u64 >= runs.total_count {
                break;
            }
        }
        let combined: CombinedStatus = api.get(
            &[REPOS, owner, name, COMMITS, sha, STATUS],
            &[(PER_PAGE, PAGE_SIZE_TEXT)],
        )?;
        checks.extend(combined.statuses.into_iter().map(status_check));
        let waiting = waiting_checks(&api, change, &pull, &checks)?;
        checks.extend(waiting);
        Ok(Checks {
            tested_sha: Some(pull.head.sha),
            items: checks,
        })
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

    /// A side's size comes from its bytes where they were read, else from
    /// GitHub's blob, so a binary file is never downloaded for it.
    fn file_revisions(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        path: &str,
    ) -> Result<FileRevisions, IntegrationError> {
        let file = changed_file_at(connection, change, path)?;
        let api = Api::new(connection)?;
        let pull = pull(&api, change)?;
        let old = revision(&api, connection, change, &pull, &file, Side::Old)?;
        let new = revision(&api, connection, change, &pull, &file, Side::New)?;
        if file.binary {
            let (old_size, new_size) = blob_sizes(&api, change, old.as_ref(), new.as_ref());
            return Ok(FileRevisions {
                path: file.path,
                old: None,
                new: None,
                binary: true,
                too_large: false,
                old_size,
                new_size,
            });
        }
        let fetched = |revision: Option<&Revision>| match revision {
            Some(revision) => read(&api, change, revision),
            None => Ok(Fetched::Absent),
        };
        let old_side = fetched(old.as_ref())?;
        let new_side = fetched(new.as_ref())?;
        let (old_size, new_size) = blob_sizes(
            &api,
            change,
            old.as_ref()
                .filter(|_| matches!(old_side, Fetched::TooLarge)),
            new.as_ref()
                .filter(|_| matches!(new_side, Fetched::TooLarge)),
        );
        let binary =
            matches!(old_side, Fetched::Binary(_)) || matches!(new_side, Fetched::Binary(_));
        let too_large =
            matches!(old_side, Fetched::TooLarge) || matches!(new_side, Fetched::TooLarge);
        let old_size = old_size.or(old_side.size());
        let new_size = new_size.or(new_side.size());
        let shown = |side: Fetched| match side {
            Fetched::Text(text) if !binary && !too_large => Some(text),
            _ => None,
        };
        Ok(FileRevisions {
            path: file.path,
            old: shown(old_side),
            new: shown(new_side),
            binary,
            too_large,
            old_size,
            new_size,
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
        let threads = all_pages(page(None)?, MAX_CONNECTION_PAGES, |after| page(Some(after)))?;
        Ok(threads.into_iter().map(thread).collect())
    }

    /// GitHub keeps every head, a fork's too, under `refs/pull/<number>/head`
    /// in the base repository. A head whose repository is gone is not in the
    /// same repository.
    fn checkout_source(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
    ) -> Result<CheckoutSource, IntegrationError> {
        let pull = pull(&Api::new(connection)?, change)?;
        let same_repository = match (&pull.head.repo, &pull.base.repo) {
            (Some(head), Some(base)) => head.full_name.eq_ignore_ascii_case(&base.full_name),
            _ => false,
        };
        Ok(CheckoutSource {
            fetch_ref: pull_head(change.number),
            head_ref: pull.head.branch.unwrap_or_default(),
            head_sha: pull.head.sha,
            same_repository,
        })
    }

    fn search_change_requests(
        &self,
        connection: &Connection,
        query: &SearchQuery,
    ) -> Result<SearchResult, IntegrationError> {
        search::search(&Api::new(connection)?, connection, query)
    }

    fn stats(
        &self,
        connection: &Connection,
        changes: &[ChangeRequestRef],
    ) -> Result<Vec<ChangeStats>, IntegrationError> {
        search::stats(&Api::new(connection)?, changes)
    }
}

fn pull_head(number: u64) -> String {
    format!("{PULL_REFS}{number}{PULL_HEAD_SUFFIX}")
}

pub(super) fn owner_and_name(repo: &RepoRef) -> Result<(&str, &str), IntegrationError> {
    let mut segments = repo.segments();
    match (segments.next(), segments.next(), segments.next()) {
        (Some(owner), Some(name), None) => Ok((owner, name)),
        _ => Err(IntegrationError::Invalid(NOT_OWNER_AND_NAME.to_owned())),
    }
}

pub(super) fn not_found(change: &ChangeRequestRef) -> IntegrationError {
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

/// `first` and the pages after it, `max_pages` in all.
pub(super) fn all_pages<T>(
    first: Nodes<T>,
    max_pages: usize,
    mut page: impl FnMut(&str) -> Result<Nodes<T>, IntegrationError>,
) -> Result<Vec<T>, IntegrationError> {
    let mut items = first.nodes;
    let mut cursor = first.page_info.cursor();
    for _ in 1..max_pages {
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

/// The file at `path` that `change` changes, refused unless `path` names a
/// file inside the repository.
pub(super) fn changed_file_at(
    connection: &Connection,
    change: &ChangeRequestRef,
    path: &str,
) -> Result<ChangedFile, IntegrationError> {
    let valid = !path.is_empty()
        && path.split(PATH_SEPARATOR).all(|component| {
            !component.is_empty() && component != CURRENT_DIRECTORY && component != PARENT_DIRECTORY
        });
    if !valid {
        return Err(IntegrationError::Invalid(INVALID_PATH.to_owned()));
    }
    GitHub
        .files(connection, change)?
        .items
        .into_iter()
        .find(|file| file.path == path)
        .ok_or_else(|| IntegrationError::NotFound(format!("{path} {NOT_CHANGED}")))
}

/// Where `side` of `file` is: the old at the merge base, under the path it
/// had before a rename, and the new at the head. `None` when the pull
/// request adds or removes it.
pub(super) fn revision(
    api: &Api<'_>,
    connection: &Connection,
    change: &ChangeRequestRef,
    pull: &Pull,
    file: &ChangedFile,
    side: Side,
) -> Result<Option<Revision>, IntegrationError> {
    Ok(match (side, file.status) {
        (Side::Old, FileStatus::Added) | (Side::New, FileStatus::Removed) => None,
        (Side::Old, _) => Some(Revision {
            path: file
                .previous_path
                .clone()
                .unwrap_or_else(|| file.path.clone()),
            commit: merge_base(api, connection, change, pull)?,
        }),
        (Side::New, _) => Some(Revision {
            path: file.path.clone(),
            commit: pull.head.sha.clone(),
        }),
    })
}

/// Where GitHub serves the contents of `revision`.
pub(super) fn contents_url(
    api: &Api<'_>,
    change: &ChangeRequestRef,
    revision: &Revision,
) -> Result<Url, IntegrationError> {
    let (owner, name) = owner_and_name(&change.repo)?;
    Ok(api.rest_url(
        &contents_segments(owner, name, &revision.path),
        &[(REF, &revision.commit)],
    ))
}

fn contents_segments<'a>(owner: &'a str, name: &'a str, path: &'a str) -> Vec<&'a str> {
    [REPOS, owner, name, CONTENTS]
        .into_iter()
        .chain(path.split(PATH_SEPARATOR))
        .collect()
}

fn read(
    api: &Api<'_>,
    change: &ChangeRequestRef,
    revision: &Revision,
) -> Result<Fetched, IntegrationError> {
    let (owner, name) = owner_and_name(&change.repo)?;
    Ok(
        match api.raw(
            &contents_segments(owner, name, &revision.path),
            &[(REF, &revision.commit)],
            MAX_SIDE_BYTES,
        )? {
            Raw::Missing => Fetched::Absent,
            Raw::TooLarge => Fetched::TooLarge,
            Raw::Content(bytes) if bytes.iter().take(BINARY_SNIFF_BYTES).any(|byte| *byte == 0) => {
                Fetched::Binary(bytes.len() as u64)
            }
            Raw::Content(bytes) => String::from_utf8(bytes).map_or_else(
                |error| Fetched::Binary(error.as_bytes().len() as u64),
                Fetched::Text,
            ),
        },
    )
}

/// The sizes of the blobs at `old` and `new`, asked for in one query and
/// only for those given. A size GitHub could not tell is unknown rather
/// than a failure of the whole read.
fn blob_sizes(
    api: &Api<'_>,
    change: &ChangeRequestRef,
    old: Option<&Revision>,
    new: Option<&Revision>,
) -> (Option<u64>, Option<u64>) {
    if old.is_none() && new.is_none() {
        return (None, None);
    }
    let expression = |revision: &Revision| format!("{}:{}", revision.commit, revision.path);
    let sizes = owner_and_name(&change.repo).and_then(|(owner, name)| {
        api.query::<RepositoryData<BlobSizes>, _>(
            &BLOB_SIZES,
            &BlobSizeVariables {
                owner,
                name,
                old: old.map(expression),
                new: new.map(expression),
                with_old: old.is_some(),
                with_new: new.is_some(),
            },
        )
    });
    match sizes {
        Ok(data) => {
            let sizes = data.repository.unwrap_or_default();
            let size = |blob: Option<BlobSize>| blob.and_then(|blob| blob.byte_size);
            (size(sizes.old), size(sizes.new))
        }
        Err(error) => {
            tracing::debug!(%error, "changed file sizes unknown");
            (None, None)
        }
    }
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
        revision: file
            .sha
            .or_else(|| file.patch.as_deref().map(patch_revision)),
    }
}

/// An id for a change GitHub names no blob for, which moves when its patch
/// does.
fn patch_revision(patch: &str) -> String {
    Sha256::digest(patch.as_bytes())
        .iter()
        .take(REVISION_BYTES)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Who reviewed and who is asked to, each once. A reviewer's latest approval,
/// change request or dismissal stands over a later comment, and a pending
/// request over any review. The author never reviews their own change.
fn reviewers(
    author: Option<&Person>,
    reviews: &[Review],
    requested: Vec<Participant>,
) -> Vec<Reviewer> {
    let mut reviewers: Vec<Reviewer> = Vec::new();
    for review in reviews {
        let Some(login) = review.author.as_ref().map(|person| &person.login) else {
            continue;
        };
        if author.is_some_and(|author| &author.login == login) {
            continue;
        }
        let outcome = match review.state {
            ReviewState::Approved => ReviewerOutcome::Approved,
            ReviewState::ChangesRequested => ReviewerOutcome::ChangesRequested,
            ReviewState::Dismissed => ReviewerOutcome::Dismissed,
            ReviewState::Commented => ReviewerOutcome::Commented,
            ReviewState::Pending => continue,
        };
        match reviewers
            .iter_mut()
            .find(|reviewer| !reviewer.participant.team && &reviewer.participant.login == login)
        {
            Some(known) if outcome != ReviewerOutcome::Commented => known.outcome = outcome,
            Some(_) => {}
            None => reviewers.push(Reviewer {
                participant: Participant {
                    login: login.clone(),
                    name: review
                        .author
                        .as_ref()
                        .and_then(|person| person.name.clone()),
                    team: false,
                },
                outcome,
            }),
        }
    }
    for participant in requested {
        match reviewers.iter_mut().find(|reviewer| {
            reviewer.participant.team == participant.team
                && reviewer.participant.login == participant.login
        }) {
            Some(known) => known.outcome = ReviewerOutcome::Requested,
            None => reviewers.push(Reviewer {
                participant,
                outcome: ReviewerOutcome::Requested,
            }),
        }
    }
    reviewers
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
