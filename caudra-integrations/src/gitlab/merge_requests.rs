//! Merge requests, read.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};

use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use url::Url;

use super::GitLab;
use super::api::{Api, Document, Raw};
use super::search;
use super::wire::{
    Approvals, Award, Changes, DEVELOPER, DiffFile, DiffRefs, Discussion, HeadPipeline, Job,
    MergeRequest, MergeRequestOf, MergeRequestState, Note, NoteReactions, Pipeline, Position,
    Project, ProjectData, REPORTER, ReviewerState, Stage, User, Version, reaction_of,
};
use crate::IntegrationError;
use crate::change_requests::ChangeRequests;
use crate::connection::Connection;
use crate::model::{
    AutoMerge, ChangeRequest, ChangeRequestDetail, ChangeRequestRef, ChangeRequestState,
    ChangeStats, ChangedFile, ChangedFiles, Check, CheckConclusion, CheckStatus, CheckoutSource,
    Checks, CloneUrls, Comment, FileRevisions, FileStatus, ListQuery, MergeMethod, Page,
    Permissions, ReactionGroup, RepoRef, Repository, ReviewDecision, ReviewVerdict, Reviewer,
    ReviewerOutcome, SearchQuery, SearchResult, Side, StateFilter, Thread, Viewer,
};

pub(super) const PROJECTS: &str = "projects";
pub(super) const MERGE_REQUESTS: &str = "merge_requests";
pub(super) const NOTES: &str = "notes";
pub(super) const AWARD_EMOJI: &str = "award_emoji";
pub(super) const PER_PAGE: &str = "per_page";
pub(super) const PAGE: &str = "page";
pub(super) const SEARCH: &str = "search";
pub(super) const IN: &str = "in";
pub(super) const TITLE: &str = "title";
pub(super) const IIDS: &str = "iids[]";
pub(super) const ORDER_BY: &str = "order_by";
pub(super) const UPDATED_AT: &str = "updated_at";
pub(super) const SORT: &str = "sort";
pub(super) const DESCENDING: &str = "desc";
pub(super) const STATE: &str = "state";
pub(super) const PAGE_SIZE: usize = 100;
pub(super) const PAGE_SIZE_TEXT: &str = "100";
pub(super) const MAX_PAGES: usize = 10;
pub(super) const MAX_SIDE_BYTES: usize = 1024 * 1024;
pub(super) const WITH_LABELS_DETAILS: &str = "with_labels_details";
pub(super) const TRUE: &str = "true";
const DISCUSSIONS: &str = "discussions";
const DIFFS: &str = "diffs";
const CHANGES: &str = "changes";
const ACCESS_RAW_DIFFS: &str = "access_raw_diffs";
const REVIEWERS: &str = "reviewers";
const APPROVALS: &str = "approvals";
const REPOSITORY: &str = "repository";
const FILES: &str = "files";
const RAW: &str = "raw";
const REF: &str = "ref";
/// What GitLab's file metadata names a file's size in.
const SIZE_HEADER: &str = "x-gitlab-size";
const VERSION: &str = "version";
const DIVERGED: &str = "include_diverged_commits_count";
const SOURCE_BRANCH: &str = "source_branch";
pub(super) const ORDER_ASCENDING: &str = "asc";
pub(super) const CREATED_AT: &str = "created_at";
const OPENED: &str = "opened";
const ALL: &str = "all";
const LIST_PAGE_SIZE: usize = 30;
const LIST_PAGE_SIZE_TEXT: &str = "30";
/// GitLab answers at most 30 diffs a page, whatever is asked for.
const DIFF_PAGE_SIZE: usize = 30;
const DIFF_PAGE_SIZE_TEXT: &str = "30";
/// GitLab shows no more than 3000 files of a merge request.
const MAX_DIFF_PAGES: usize = 100;
pub(super) const FIRST_PAGE: usize = 1;
/// As git decides: a NUL among the first bytes makes a file binary.
const BINARY_SNIFF_BYTES: usize = 8000;
const BINARY_DIFF: &str = "Binary files ";
const PATH_SEPARATOR: char = '/';
const CURRENT_DIRECTORY: &str = ".";
const PARENT_DIRECTORY: &str = "..";
const ADDED_LINE: char = '+';
const REMOVED_LINE: char = '-';
const CONTEXT_LINE: char = ' ';
const HUNK_MARK: &str = "@@";
const TEXT_POSITION: &str = "text";
const DIFF_NOTE: &str = "DiffNote";
const GLOBAL_ID_SEPARATOR: char = '/';
const REVISION_SEPARATOR: &[u8] = b"\n";
const REVISION_BYTES: usize = 8;
const USERS_SHOWN: usize = 3;
const VERSION_SEPARATOR: char = '.';
/// The first GitLab whose reviews can ask for changes.
const REQUEST_CHANGES_SINCE: (u32, u32) = (18, 9);
const MERGE_REF: &str = "refs/merge-requests";
const HEAD_REF: &str = "head";
const PIPELINE_CHECK: &str = "Pipeline";
const STAGE_SEPARATOR: &str = " / ";
const MERGE_METHOD_FAST_FORWARD: &str = "ff";
const SQUASH_ALWAYS: &str = "always";
const SQUASH_NEVER: &str = "never";
const SQUASH_FIRST: &str = "default_on";
const REVIEWED: &str = "reviewed";
const APPROVED: &str = "approved";
const REQUESTED_CHANGES: &str = "requested_changes";
const INVALID_PATH: &str = "Path must name a file inside the repository";
const INVALID_CURSOR: &str = "The cursor is not one this list gave";
pub(super) const NOT_CHANGED: &str = "is not changed in this merge request";
const NO_DIFF_REFS: &str = "GitLab has not worked out this merge request's changes yet";
const NOT_FOUND: &str = "was not found";

pub(super) const CHECKS: Document = Document {
    operation: "MergeRequestChecks",
    text: "query MergeRequestChecks($project: ID!, $iid: String!) { project(fullPath: $project) { \
           mergeRequest(iid: $iid) { headPipeline { sha stages { nodes { name jobs { nodes { \
           name status allowFailure retried webPath startedAt finishedAt } } } } } } } }",
};

const NOTE_REACTIONS: Document = Document {
    operation: "MergeRequestNoteReactions",
    text: "query MergeRequestNoteReactions($project: ID!, $iid: String!, $after: String) { \
           project(fullPath: $project) { mergeRequest(iid: $iid) { notes(first: 100, after: $after) { \
           pageInfo { hasNextPage endCursor } nodes { id awardEmoji { nodes { name user { username } } } } \
           } } } }",
};

/// Whether each connection's GitLab can ask for changes in a review, once
/// asked.
static REQUESTS_CHANGES: LazyLock<Mutex<HashMap<String, bool>>> = LazyLock::new(Default::default);

#[derive(Serialize)]
struct MergeRequestVariables<'a> {
    project: &'a str,
    iid: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    after: Option<&'a str>,
}

/// Who the signed-in account is on one project.
pub(super) struct Standing {
    pub viewer: User,
    pub access: u32,
}

impl Standing {
    pub fn read(api: &Api<'_>, repo: &RepoRef) -> Result<(Self, Project), IntegrationError> {
        let project = project(api, repo)?;
        let standing = Self {
            viewer: api.viewer()?,
            access: project.access_level(),
        };
        Ok((standing, project))
    }

    pub fn writes(&self) -> bool {
        self.access >= DEVELOPER
    }

    pub fn is(&self, user: Option<&User>) -> bool {
        user.is_some_and(|user| user.id == self.viewer.id)
    }
}

impl ChangeRequests for GitLab {
    fn repository(
        &self,
        connection: &Connection,
        repo: &RepoRef,
    ) -> Result<Repository, IntegrationError> {
        let found = project(&Api::new(connection)?, repo)?;
        let can_create = found.permissions.is_none() || found.access_level() >= DEVELOPER;
        Ok(Repository {
            default_branch: found.default_branch.clone().unwrap_or_default(),
            can_create,
            clone_urls: Some(clone_urls(&found)),
        })
    }

    fn list(
        &self,
        connection: &Connection,
        repo: &RepoRef,
        query: &ListQuery,
    ) -> Result<Page<ChangeRequest>, IntegrationError> {
        let page = cursor_page(query.cursor.as_deref())?;
        let page_text = page.to_string();
        let mut params = vec![
            (
                STATE,
                match query.state {
                    StateFilter::Open => OPENED,
                    StateFilter::Closed | StateFilter::All => ALL,
                },
            ),
            (ORDER_BY, UPDATED_AT),
            (SORT, DESCENDING),
            (WITH_LABELS_DETAILS, TRUE),
            (PER_PAGE, LIST_PAGE_SIZE_TEXT),
            (PAGE, page_text.as_str()),
        ];
        if let Some(branch) = &query.branch {
            params.push((SOURCE_BRANCH, branch));
        }
        let found: Vec<MergeRequest> =
            Api::new(connection)?.get(&[PROJECTS, repo.as_str(), MERGE_REQUESTS], &params)?;
        let full = found.len() == LIST_PAGE_SIZE;
        Ok(Page {
            items: found
                .into_iter()
                .map(MergeRequest::summary)
                .filter(|change| {
                    query.state != StateFilter::Closed || change.state != ChangeRequestState::Open
                })
                .collect(),
            next_cursor: full.then(|| (page + 1).to_string()),
        })
    }

    fn get(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
    ) -> Result<ChangeRequestDetail, IntegrationError> {
        let api = Api::new(connection)?;
        let iid = change.number.to_string();
        let merge_request: MergeRequest = api.get(
            &[PROJECTS, change.repo.as_str(), MERGE_REQUESTS, &iid],
            &[(DIVERGED, TRUE), (WITH_LABELS_DETAILS, TRUE)],
        )?;
        let (standing, project) = Standing::read(&api, &change.repo)?;
        let is_author = standing.is(merge_request.author.as_ref());
        let writes = standing.writes();
        let open = merge_request.state == MergeRequestState::Opened;
        let can_merge = merge_request
            .user
            .as_ref()
            .is_some_and(|user| user.can_merge);
        let can_update = writes || is_author;
        let comment = !merge_request.locked() || writes;
        let reactions = note_reactions(&api, change, &standing.viewer);
        let comments_list = pages::<Note>(
            &api,
            &[PROJECTS, change.repo.as_str(), MERGE_REQUESTS, &iid, NOTES],
            &[(SORT, ORDER_ASCENDING), (ORDER_BY, CREATED_AT)],
        )?
        .into_iter()
        .filter(|note| !note.system && note.kind.as_deref() != Some(DIFF_NOTE))
        .map(|note| comment_of(connection, change, Some(&standing.viewer), note, &reactions))
        .collect();
        let awards = pages::<Award>(
            &api,
            &[
                PROJECTS,
                change.repo.as_str(),
                MERGE_REQUESTS,
                &iid,
                AWARD_EMOJI,
            ],
            &[],
        )?;
        let (reviewers, review_decision) = reviewers(&api, change, &merge_request);
        let merge_methods = merge_methods(&project);
        let auto_merge = merge_request
            .merge_when_pipeline_succeeds
            .then(|| AutoMerge {
                method: if merge_request.squash {
                    MergeMethod::Squash
                } else {
                    merge_methods
                        .iter()
                        .copied()
                        .find(|method| *method != MergeMethod::Squash)
                        .unwrap_or(MergeMethod::Merge)
                },
                enabled_by: merge_request.merge_user.clone().map(Into::into),
            });
        let verdicts =
            (!requests_changes(&api)).then(|| vec![ReviewVerdict::Approve, ReviewVerdict::Comment]);
        let mergeable = merge_request.mergeable();
        let behind_by = merge_request.diverged_commits_count;
        let auto_merge_allowed = merge_request.head_pipeline.is_some();
        let body = merge_request.description.clone().unwrap_or_default();
        let same_project = merge_request.source_project_id == merge_request.target_project_id;
        let mut summary = merge_request.summary();
        summary.review_decision = review_decision;
        Ok(ChangeRequestDetail {
            summary,
            body,
            mergeable,
            permissions: Permissions {
                comment,
                review: comment,
                merge: can_merge,
                resolve: writes || is_author,
                close: can_update,
            },
            viewer: Viewer {
                can_update,
                can_merge,
                can_triage: standing.access >= REPORTER,
                can_update_branch: open && writes,
                can_delete_branch: !open && writes && same_project,
                can_approve_workflows: false,
                is_author,
            },
            reactions: reaction_groups(&awards, &standing.viewer.username),
            reviewers,
            auto_merge,
            auto_merge_allowed,
            merge_queue: false,
            behind_by,
            merge_methods: Some(merge_methods),
            verdicts,
            comments_list,
            reviews: Vec::new(),
        })
    }

    fn checks(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
    ) -> Result<Checks, IntegrationError> {
        let api = Api::new(connection)?;
        let staged = api.query::<ProjectData<HeadPipeline>, _>(
            &CHECKS,
            &MergeRequestVariables {
                project: change.repo.as_str(),
                iid: change.number.to_string(),
                after: None,
            },
        );
        match staged {
            Ok(data) => {
                let pipeline = data
                    .project
                    .and_then(|project| project.merge_request)
                    .ok_or_else(|| not_found(change))?
                    .head_pipeline;
                Ok(pipeline
                    .map(|pipeline| Checks {
                        tested_sha: pipeline.sha,
                        items: pipeline
                            .stages
                            .map(|stages| job_checks(connection, stages.nodes))
                            .unwrap_or_default(),
                    })
                    .unwrap_or_default())
            }
            Err(
                error @ (IntegrationError::Unauthorized(_) | IntegrationError::RateLimited { .. }),
            ) => Err(error),
            Err(_) => Ok(merge_request(&api, change)?
                .head_pipeline
                .map(|pipeline| Checks {
                    tested_sha: pipeline.sha.clone(),
                    items: vec![pipeline_check(pipeline)],
                })
                .unwrap_or_default()),
        }
    }

    fn files(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
    ) -> Result<ChangedFiles, IntegrationError> {
        let api = Api::new(connection)?;
        let head = merge_request(&api, change)?.head_sha().to_owned();
        let (files, truncated) = diff_files(&api, change)?;
        Ok(ChangedFiles {
            items: files.iter().map(|file| changed_file(file, &head)).collect(),
            truncated,
        })
    }

    /// A side's size comes from its bytes where they were read, else from
    /// GitLab's file metadata, so a binary file is never downloaded for it.
    fn file_revisions(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        path: &str,
    ) -> Result<FileRevisions, IntegrationError> {
        let api = Api::new(connection)?;
        let ChangedAt { file, old, new } = changed_file_at(&api, change, path)?;
        let size = |revision: Option<&Revision>| {
            revision.and_then(|revision| blob_size(&api, &change.repo, revision))
        };
        if file.binary {
            return Ok(FileRevisions {
                path: file.path,
                old: None,
                new: None,
                binary: true,
                too_large: false,
                old_size: size(old.as_ref()),
                new_size: size(new.as_ref()),
            });
        }
        let fetched = |revision: Option<&Revision>| match revision {
            Some(revision) => read(&api, &change.repo, revision),
            None => Ok(Fetched::Absent),
        };
        let old_side = fetched(old.as_ref())?;
        let new_side = fetched(new.as_ref())?;
        let side_size = |side: &Fetched, revision: Option<&Revision>| match side {
            Fetched::TooLarge => size(revision),
            _ => side.size(),
        };
        let old_size = side_size(&old_side, old.as_ref());
        let new_size = side_size(&new_side, new.as_ref());
        let binary =
            matches!(old_side, Fetched::Binary(_)) || matches!(new_side, Fetched::Binary(_));
        let too_large =
            matches!(old_side, Fetched::TooLarge) || matches!(new_side, Fetched::TooLarge);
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
        let merge_request = merge_request(&api, change)?;
        let (standing, _) = Standing::read(&api, &change.repo)?;
        let iid = change.number.to_string();
        let discussions: Vec<Discussion> = pages(
            &api,
            &[
                PROJECTS,
                change.repo.as_str(),
                MERGE_REQUESTS,
                &iid,
                DISCUSSIONS,
            ],
            &[],
        )?;
        let reactions = note_reactions(&api, change, &standing.viewer);
        let author = standing.is(merge_request.author.as_ref());
        let can_resolve = standing.writes() || author;
        let can_reply = !merge_request.locked() || standing.writes();
        Ok(discussions
            .into_iter()
            .filter_map(|discussion| {
                let notes: Vec<Note> = discussion
                    .notes
                    .into_iter()
                    .filter(|note| !note.system)
                    .collect();
                let first = notes.first()?;
                let position = first.position.clone().filter(|position| {
                    position
                        .position_type
                        .as_deref()
                        .is_none_or(|kind| kind == TEXT_POSITION)
                })?;
                let path = position.new_path.clone().or(position.old_path.clone())?;
                let (side, line) = match (position.new_line, position.old_line) {
                    (Some(line), _) => (Side::New, Some(line)),
                    (None, Some(line)) => (Side::Old, Some(line)),
                    (None, None) => (Side::New, None),
                };
                let start_line = position
                    .line_range
                    .as_ref()
                    .and_then(|range| match side {
                        Side::New => range.start.new_line,
                        Side::Old => range.start.old_line,
                    })
                    .filter(|start| Some(*start) != line);
                let resolvable = first.resolvable;
                let resolved = resolvable
                    && notes
                        .iter()
                        .filter(|note| note.resolvable)
                        .all(|note| note.resolved);
                Some(Thread {
                    id: discussion.id,
                    path,
                    line,
                    start_line,
                    side,
                    resolved,
                    outdated: outdated(&position, merge_request.diff_refs.as_ref()),
                    can_resolve: resolvable && can_resolve,
                    can_reply,
                    comments: notes
                        .into_iter()
                        .map(|note| {
                            comment_of(connection, change, Some(&standing.viewer), note, &reactions)
                        })
                        .collect(),
                })
            })
            .collect())
    }

    fn checkout_source(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
    ) -> Result<CheckoutSource, IntegrationError> {
        let found = merge_request(&Api::new(connection)?, change)?;
        Ok(CheckoutSource {
            fetch_ref: format!("{MERGE_REF}/{}/{HEAD_REF}", change.number),
            head_sha: found.head_sha().to_owned(),
            same_repository: found.source_project_id == found.target_project_id,
            head_ref: found.source_branch,
        })
    }

    fn search_change_requests(
        &self,
        connection: &Connection,
        query: &SearchQuery,
    ) -> Result<SearchResult, IntegrationError> {
        search::search(&Api::new(connection)?, query)
    }

    fn stats(
        &self,
        connection: &Connection,
        changes: &[ChangeRequestRef],
    ) -> Result<Vec<ChangeStats>, IntegrationError> {
        search::stats(&Api::new(connection)?, changes)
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

/// A changed file and where each of its sides is, `None` for a side the
/// merge request adds or removes it on.
pub(super) struct ChangedAt {
    pub file: ChangedFile,
    pub old: Option<Revision>,
    pub new: Option<Revision>,
}

pub(super) fn project(api: &Api<'_>, repo: &RepoRef) -> Result<Project, IntegrationError> {
    api.get(&[PROJECTS, repo.as_str()], &[])
}

pub(super) fn merge_request(
    api: &Api<'_>,
    change: &ChangeRequestRef,
) -> Result<MergeRequest, IntegrationError> {
    api.get(
        &[
            PROJECTS,
            change.repo.as_str(),
            MERGE_REQUESTS,
            &change.number.to_string(),
        ],
        &[],
    )
}

/// The merge request as GitLab holds it now, never a kept answer, for an
/// action that checks its head first.
pub(super) fn fresh_merge_request(
    api: &Api<'_>,
    change: &ChangeRequestRef,
) -> Result<MergeRequest, IntegrationError> {
    api.get_fresh(
        &[
            PROJECTS,
            change.repo.as_str(),
            MERGE_REQUESTS,
            &change.number.to_string(),
        ],
        &[],
    )
}

pub(super) fn diff_refs(merge_request: &MergeRequest) -> Result<&DiffRefs, IntegrationError> {
    merge_request
        .diff_refs
        .as_ref()
        .ok_or_else(|| IntegrationError::Failed(NO_DIFF_REFS.to_owned()))
}

pub(super) fn not_found(change: &ChangeRequestRef) -> IntegrationError {
    IntegrationError::NotFound(format!("{}!{} {NOT_FOUND}", change.repo, change.number))
}

pub(super) fn cursor_page(cursor: Option<&str>) -> Result<usize, IntegrationError> {
    match cursor {
        Some(cursor) => cursor
            .parse::<usize>()
            .ok()
            .filter(|page| *page > FIRST_PAGE)
            .ok_or_else(|| IntegrationError::Invalid(INVALID_CURSOR.to_owned())),
        None => Ok(FIRST_PAGE),
    }
}

/// Every page of a REST list, up to [`MAX_PAGES`], stopping at a short one.
pub(super) fn pages<T: DeserializeOwned>(
    api: &Api<'_>,
    segments: &[&str],
    query: &[(&str, &str)],
) -> Result<Vec<T>, IntegrationError> {
    let mut items = Vec::new();
    for page in FIRST_PAGE..=MAX_PAGES {
        let page = page.to_string();
        let found: Vec<T> = api.get(
            segments,
            &[query, &[(PER_PAGE, PAGE_SIZE_TEXT), (PAGE, page.as_str())]].concat(),
        )?;
        let full = found.len() == PAGE_SIZE;
        items.extend(found);
        if !full {
            break;
        }
    }
    Ok(items)
}

pub(super) fn clone_urls(project: &Project) -> CloneUrls {
    CloneUrls {
        https: project.http_url_to_repo.clone(),
        ssh: project.ssh_url_to_repo.clone(),
    }
}

/// The ways `project` merges, the one it suggests first: merge commits or
/// fast-forward, each with squashing unless the project never squashes.
pub(super) fn merge_methods(project: &Project) -> Vec<MergeMethod> {
    let base = if project.merge_method.as_deref() == Some(MERGE_METHOD_FAST_FORWARD) {
        MergeMethod::Rebase
    } else {
        MergeMethod::Merge
    };
    match project.squash_option.as_deref() {
        Some(SQUASH_ALWAYS) => vec![MergeMethod::Squash],
        Some(SQUASH_NEVER) => vec![base],
        Some(SQUASH_FIRST) => vec![MergeMethod::Squash, base],
        _ => vec![base, MergeMethod::Squash],
    }
}

/// Whether this connection's GitLab is new enough to ask for changes in a
/// review, asked once per connection.
pub(super) fn requests_changes(api: &Api<'_>) -> bool {
    let connection = api.connection();
    let key = format!("{}\n{}", connection.id(), connection.host());
    let known = REQUESTS_CHANGES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key)
        .copied();
    if let Some(known) = known {
        return known;
    }
    let Ok(version) = api.get::<Version>(&[VERSION], &[]) else {
        return false;
    };
    let requests = version_at_least(&version.version, REQUEST_CHANGES_SINCE);
    REQUESTS_CHANGES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(key, requests);
    requests
}

/// Whether `version`, such as `18.9.0-ee`, is at least `major.minor`.
pub(super) fn version_at_least(version: &str, (major, minor): (u32, u32)) -> bool {
    let mut parts = version.split(VERSION_SEPARATOR).map(|part| {
        part.chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse::<u32>()
            .unwrap_or(0)
    });
    let found = (parts.next().unwrap_or(0), parts.next().unwrap_or(0));
    found >= (major, minor)
}

/// The files a merge request changes, 30 a page as GitLab lists them, or
/// all at once from the older endpoint where the paged one is missing.
pub(super) fn diff_files(
    api: &Api<'_>,
    change: &ChangeRequestRef,
) -> Result<(Vec<DiffFile>, bool), IntegrationError> {
    let iid = change.number.to_string();
    let mut files = Vec::new();
    for page in FIRST_PAGE..=MAX_DIFF_PAGES {
        let page_text = page.to_string();
        let found: Vec<DiffFile> = match api.get(
            &[PROJECTS, change.repo.as_str(), MERGE_REQUESTS, &iid, DIFFS],
            &[(PER_PAGE, DIFF_PAGE_SIZE_TEXT), (PAGE, &page_text)],
        ) {
            Err(IntegrationError::NotFound(_)) if page == FIRST_PAGE => {
                let changes: Changes = api.get(
                    &[
                        PROJECTS,
                        change.repo.as_str(),
                        MERGE_REQUESTS,
                        &iid,
                        CHANGES,
                    ],
                    &[(ACCESS_RAW_DIFFS, TRUE)],
                )?;
                return Ok((changes.changes, changes.overflow));
            }
            found => found?,
        };
        let full = found.len() == DIFF_PAGE_SIZE;
        files.extend(found);
        if !full {
            return Ok((files, false));
        }
    }
    Ok((files, true))
}

pub(super) fn changed_file(file: &DiffFile, head_sha: &str) -> ChangedFile {
    let status = if file.new_file {
        FileStatus::Added
    } else if file.deleted_file {
        FileStatus::Removed
    } else if file.renamed_file {
        FileStatus::Renamed
    } else {
        FileStatus::Modified
    };
    let (additions, deletions) =
        file.diff
            .lines()
            .fold((0, 0), |(added, removed), line| match line.chars().next() {
                Some(ADDED_LINE) => (added + 1, removed),
                Some(REMOVED_LINE) => (added, removed + 1),
                _ => (added, removed),
            });
    let omitted = file.too_large || file.collapsed;
    ChangedFile {
        binary: file.diff.starts_with(BINARY_DIFF)
            || (file.diff.is_empty() && !file.renamed_file && !omitted),
        path: file.new_path.clone(),
        previous_path: file.renamed_file.then(|| file.old_path.clone()),
        status,
        additions,
        deletions,
        revision: Some(revision(file, head_sha)),
    }
}

/// An id of the file's change: its path, mode and diff, and the head too
/// when GitLab left the diff out, since then nothing else says it changed.
fn revision(file: &DiffFile, head_sha: &str) -> String {
    let mut digest = Sha256::new();
    for part in [
        file.new_path.as_bytes(),
        file.b_mode.as_deref().unwrap_or_default().as_bytes(),
        file.diff.as_bytes(),
    ] {
        digest.update(part);
        digest.update(REVISION_SEPARATOR);
    }
    if file.diff.is_empty() && (file.too_large || file.collapsed) {
        digest.update(head_sha.as_bytes());
    }
    digest
        .finalize()
        .iter()
        .take(REVISION_BYTES)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The old and new line numbers `line` on `side` has in `diff`. A line the
/// change added or removed has only one. Any other line has both.
pub(super) fn line_pair(diff: &str, side: Side, line: u64) -> (Option<u64>, Option<u64>) {
    let outside = |offset: i64| {
        let other = line as i64 + if side == Side::New { -offset } else { offset };
        let other = u64::try_from(other).ok().filter(|other| *other > 0);
        match side {
            Side::New => (other, Some(line)),
            Side::Old => (Some(line), other),
        }
    };
    let mut offset = 0i64;
    let mut lines = diff.lines().peekable();
    while let Some(header) = lines.next() {
        let Some((old_start, new_start)) = hunk_starts(header) else {
            continue;
        };
        let start = if side == Side::New {
            new_start
        } else {
            old_start
        };
        if line < start {
            return outside(offset);
        }
        let (mut old, mut new) = (old_start, new_start);
        while let Some(body) = lines.next_if(|body| !body.starts_with(HUNK_MARK)) {
            match body.chars().next() {
                Some(ADDED_LINE) => {
                    if side == Side::New && new == line {
                        return (None, Some(new));
                    }
                    new += 1;
                }
                Some(REMOVED_LINE) => {
                    if side == Side::Old && old == line {
                        return (Some(old), None);
                    }
                    old += 1;
                }
                Some(CONTEXT_LINE) | None => {
                    if (side == Side::New && new == line) || (side == Side::Old && old == line) {
                        return (Some(old), Some(new));
                    }
                    old += 1;
                    new += 1;
                }
                Some(_) => {}
            }
        }
        offset = new as i64 - old as i64;
    }
    outside(offset)
}

/// The old and new start lines of a hunk header such as
/// `@@ -1,3 +1,5 @@`.
fn hunk_starts(header: &str) -> Option<(u64, u64)> {
    let ranges = header.strip_prefix(HUNK_MARK)?.split(HUNK_MARK).next()?;
    let mut parts = ranges.split_whitespace();
    let start = |part: Option<&str>, mark: char| {
        part?
            .strip_prefix(mark)?
            .split(',')
            .next()?
            .parse::<u64>()
            .ok()
    };
    Some((
        start(parts.next(), REMOVED_LINE)?,
        start(parts.next(), ADDED_LINE)?,
    ))
}

/// A thread whose position GitLab did not move to the current diff points
/// at code that has changed since.
pub(super) fn outdated(position: &Position, refs: Option<&DiffRefs>) -> bool {
    let Some(refs) = refs else {
        return false;
    };
    [
        (&position.base_sha, &refs.base_sha),
        (&position.start_sha, &refs.start_sha),
        (&position.head_sha, &refs.head_sha),
    ]
    .into_iter()
    .any(|(at, current)| at.as_ref().is_some_and(|at| at != current))
}

/// The file at `path` that `change` changes, the old side at the diff's base
/// under the path it had before a rename and the new at its head. Refused
/// unless `path` names a file inside the repository.
pub(super) fn changed_file_at(
    api: &Api<'_>,
    change: &ChangeRequestRef,
    path: &str,
) -> Result<ChangedAt, IntegrationError> {
    let valid = !path.is_empty()
        && path.split(PATH_SEPARATOR).all(|component| {
            !component.is_empty() && component != CURRENT_DIRECTORY && component != PARENT_DIRECTORY
        });
    if !valid {
        return Err(IntegrationError::Invalid(INVALID_PATH.to_owned()));
    }
    let merge_request = merge_request(api, change)?;
    let refs = diff_refs(&merge_request)?;
    let (files, _) = diff_files(api, change)?;
    let diff = files
        .into_iter()
        .find(|file| file.new_path == path)
        .ok_or_else(|| IntegrationError::NotFound(format!("{path} {NOT_CHANGED}")))?;
    let file = changed_file(&diff, &refs.head_sha);
    Ok(ChangedAt {
        old: (file.status != FileStatus::Added).then(|| Revision {
            path: diff.old_path,
            commit: refs.base_sha.clone(),
        }),
        new: (file.status != FileStatus::Removed).then(|| Revision {
            path: diff.new_path,
            commit: refs.head_sha.clone(),
        }),
        file,
    })
}

/// Where GitLab serves the bytes of `revision`.
pub(super) fn raw_url(api: &Api<'_>, repo: &RepoRef, revision: &Revision) -> Url {
    api.url(
        &[
            PROJECTS,
            repo.as_str(),
            REPOSITORY,
            FILES,
            &revision.path,
            RAW,
        ],
        &[(REF, &revision.commit)],
    )
}

fn read(api: &Api<'_>, repo: &RepoRef, revision: &Revision) -> Result<Fetched, IntegrationError> {
    Ok(
        match api.raw(
            &[
                PROJECTS,
                repo.as_str(),
                REPOSITORY,
                FILES,
                &revision.path,
                RAW,
            ],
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

/// The size GitLab's file metadata tells of `revision`, without its bytes.
/// A size GitLab could not tell is unknown rather than a failure of the
/// whole read.
fn blob_size(api: &Api<'_>, repo: &RepoRef, revision: &Revision) -> Option<u64> {
    match api.head(
        &[PROJECTS, repo.as_str(), REPOSITORY, FILES, &revision.path],
        &[(REF, &revision.commit)],
    ) {
        Ok(response) => response
            .header(SIZE_HEADER)
            .and_then(|size| size.parse().ok()),
        Err(error) => {
            tracing::debug!(%error, "changed file size unknown");
            None
        }
    }
}

pub(super) fn note_url(connection: &Connection, change: &ChangeRequestRef, note: u64) -> String {
    format!(
        "https://{}/{}/-/{MERGE_REQUESTS}/{}#note_{note}",
        connection.host(),
        change.repo,
        change.number
    )
}

pub(super) fn comment_of(
    connection: &Connection,
    change: &ChangeRequestRef,
    viewer: Option<&User>,
    note: Note,
    reactions: &HashMap<u64, Vec<ReactionGroup>>,
) -> Comment {
    Comment {
        id: note.id.to_string(),
        can_edit: viewer.is_some_and(|viewer| {
            note.author
                .as_ref()
                .is_some_and(|author| author.id == viewer.id)
        }),
        url: Some(note_url(connection, change, note.id)),
        reactions: reactions.get(&note.id).cloned().unwrap_or_default(),
        author: note.author.map(Into::into),
        body: note.body,
        created_at: note.created_at,
        updated_at: note.updated_at,
    }
}

/// A note the signed-in account just wrote.
pub(super) fn own_comment(
    connection: &Connection,
    change: &ChangeRequestRef,
    note: Note,
) -> Comment {
    Comment {
        can_edit: true,
        ..comment_of(connection, change, None, note, &HashMap::new())
    }
}

/// Awards grouped by reaction in the order the picker offers them. Emoji
/// with no reaction of their own are left out.
pub(super) fn reaction_groups(awards: &[Award], viewer: &str) -> Vec<ReactionGroup> {
    grouped(
        awards
            .iter()
            .map(|award| (award.name.as_str(), award.user.username.as_str())),
        viewer,
    )
}

fn grouped<'a>(
    awards: impl Iterator<Item = (&'a str, &'a str)>,
    viewer: &str,
) -> Vec<ReactionGroup> {
    let mut groups: Vec<ReactionGroup> = Vec::new();
    for (name, user) in awards {
        let Some(reaction) = reaction_of(name) else {
            continue;
        };
        let group = match groups
            .iter_mut()
            .position(|group| group.reaction == reaction)
        {
            Some(index) => &mut groups[index],
            None => {
                groups.push(ReactionGroup {
                    reaction,
                    count: 0,
                    viewer_reacted: false,
                    users: Vec::new(),
                });
                groups.last_mut().unwrap_or_else(|| unreachable!())
            }
        };
        group.count += 1;
        group.viewer_reacted |= user == viewer;
        if group.users.len() < USERS_SHOWN {
            group.users.push(user.to_owned());
        }
    }
    groups.sort_by_key(|group| group.reaction as usize);
    groups
}

/// The reactions on every note, by note id. GitLab reads them in one
/// query. When it cannot, the notes show none rather than failing.
fn note_reactions(
    api: &Api<'_>,
    change: &ChangeRequestRef,
    viewer: &User,
) -> HashMap<u64, Vec<ReactionGroup>> {
    let mut reactions = HashMap::new();
    let mut after: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let Ok(data) = api.query::<ProjectData<NoteReactions>, _>(
            &NOTE_REACTIONS,
            &MergeRequestVariables {
                project: change.repo.as_str(),
                iid: change.number.to_string(),
                after: after.as_deref(),
            },
        ) else {
            break;
        };
        let Some(notes) = data
            .project
            .and_then(|project: MergeRequestOf<NoteReactions>| project.merge_request)
            .map(|merge_request| merge_request.notes)
        else {
            break;
        };
        for note in notes.nodes {
            let Some(id) = note
                .id
                .rsplit(GLOBAL_ID_SEPARATOR)
                .next()
                .and_then(|id| id.parse::<u64>().ok())
            else {
                continue;
            };
            let awards = note
                .award_emoji
                .map(|awards| awards.nodes)
                .unwrap_or_default();
            let groups = grouped(
                awards.iter().filter_map(|award| {
                    Some((award.name.as_str(), award.user.as_ref()?.username.as_str()))
                }),
                &viewer.username,
            );
            if !groups.is_empty() {
                reactions.insert(id, groups);
            }
        }
        after = notes.page_info.cursor();
        if after.is_none() {
            break;
        }
    }
    reactions
}

/// Everyone asked to review, with how they answered, and approvers who
/// were not asked. A GitLab without per-reviewer states lists those asked
/// as still requested.
fn reviewers(
    api: &Api<'_>,
    change: &ChangeRequestRef,
    merge_request: &MergeRequest,
) -> (Vec<Reviewer>, Option<ReviewDecision>) {
    let iid = change.number.to_string();
    let states: Vec<(User, ReviewerOutcome)> = api
        .get::<Vec<ReviewerState>>(
            &[
                PROJECTS,
                change.repo.as_str(),
                MERGE_REQUESTS,
                &iid,
                REVIEWERS,
            ],
            &[],
        )
        .map(|states| {
            states
                .into_iter()
                .map(|state| {
                    let outcome = match state.state.as_str() {
                        APPROVED => ReviewerOutcome::Approved,
                        REQUESTED_CHANGES => ReviewerOutcome::ChangesRequested,
                        REVIEWED => ReviewerOutcome::Commented,
                        _ => ReviewerOutcome::Requested,
                    };
                    (state.user, outcome)
                })
                .collect()
        })
        .unwrap_or_else(|_| {
            merge_request
                .reviewers
                .iter()
                .cloned()
                .map(|user| (user, ReviewerOutcome::Requested))
                .collect()
        });
    let approvals = api
        .get::<Approvals>(
            &[
                PROJECTS,
                change.repo.as_str(),
                MERGE_REQUESTS,
                &iid,
                APPROVALS,
            ],
            &[],
        )
        .ok();
    let mut reviewers: Vec<Reviewer> = states
        .into_iter()
        .map(|(user, outcome)| Reviewer {
            participant: user.into(),
            outcome,
        })
        .collect();
    for approver in approvals
        .iter()
        .flat_map(|approvals| &approvals.approved_by)
    {
        match reviewers
            .iter_mut()
            .find(|reviewer| reviewer.participant.login == approver.user.username)
        {
            Some(reviewer) => reviewer.outcome = ReviewerOutcome::Approved,
            None => reviewers.push(Reviewer {
                participant: approver.user.clone().into(),
                outcome: ReviewerOutcome::Approved,
            }),
        }
    }
    let outcomes =
        |wanted: ReviewerOutcome| reviewers.iter().any(|reviewer| reviewer.outcome == wanted);
    let decision = if outcomes(ReviewerOutcome::ChangesRequested) {
        Some(ReviewDecision::ChangesRequested)
    } else if approvals
        .as_ref()
        .is_some_and(|approvals| approvals.approvals_left.unwrap_or(0) > 0)
    {
        Some(ReviewDecision::ReviewRequired)
    } else if outcomes(ReviewerOutcome::Approved) {
        Some(ReviewDecision::Approved)
    } else {
        None
    };
    (reviewers, decision)
}

fn job_checks(connection: &Connection, stages: Vec<Stage>) -> Vec<Check> {
    stages
        .into_iter()
        .flat_map(|stage| {
            let stage_name = stage.name.unwrap_or_default();
            stage
                .jobs
                .map(|jobs| jobs.nodes)
                .unwrap_or_default()
                .into_iter()
                .filter(|job| job.retried != Some(true))
                .map(move |job| job_check(connection, &stage_name, job))
        })
        .collect()
}

fn job_check(connection: &Connection, stage: &str, job: Job) -> Check {
    let (status, conclusion) = check_state(
        &job.status.unwrap_or_default().to_ascii_lowercase(),
        job.allow_failure,
    );
    Check {
        name: format!("{stage}{STAGE_SEPARATOR}{}", job.name.unwrap_or_default()),
        status,
        conclusion,
        url: job
            .web_path
            .map(|path| format!("https://{}{path}", connection.host())),
        started_at: job.started_at,
        completed_at: job.finished_at.filter(|_| status == CheckStatus::Completed),
        summary: None,
    }
}

fn pipeline_check(pipeline: Pipeline) -> Check {
    let (status, conclusion) = check_state(&pipeline.status, false);
    Check {
        name: PIPELINE_CHECK.to_owned(),
        status,
        conclusion,
        url: pipeline.web_url,
        started_at: pipeline.started_at.or(pipeline.created_at),
        completed_at: pipeline
            .finished_at
            .filter(|_| status == CheckStatus::Completed),
        summary: None,
    }
}

/// A job or pipeline status in lowercase. A failure that is allowed counts
/// as neutral, and a manual job waits on someone unless it may be skipped.
pub(super) fn check_state(
    status: &str,
    allow_failure: bool,
) -> (CheckStatus, Option<CheckConclusion>) {
    let done = |conclusion| (CheckStatus::Completed, Some(conclusion));
    match status {
        "success" => done(CheckConclusion::Success),
        "failed" if allow_failure => done(CheckConclusion::Neutral),
        "failed" => done(CheckConclusion::Failure),
        "canceled" => done(CheckConclusion::Cancelled),
        "skipped" => done(CheckConclusion::Skipped),
        "manual" if allow_failure => done(CheckConclusion::Neutral),
        "manual" => done(CheckConclusion::ActionRequired),
        "running" | "canceling" => (CheckStatus::InProgress, None),
        _ => (CheckStatus::Queued, None),
    }
}
