//! Pull requests, read.

use std::collections::HashMap;

use sha2::{Digest, Sha256};

use super::api::{Api, MAX_PAGES, PAGE_SIZE, Raw, cursor_page, path_segments, repo_path};
use super::collaboration::{REACTIONS, owner, reactions_at, with_reactions};
use super::wire::{
    APPROVED, COMMENT, ChangedFileReply, CombinedStatus, CommitStatus, Compare, IssueComment,
    PullRequest, PullReview, REQUEST_CHANGES, REQUEST_REVIEW, RepoReply, ReviewComment,
    TimelineEvent, User, WorkflowRun, WorkflowRuns, checks_summary, team_participant,
};
use super::{Flavor, Forge, search, version};
use crate::IntegrationError;
use crate::change_requests::ChangeRequests;
use crate::connection::Connection;
use crate::model::{
    AutoMerge, ChangeRequest, ChangeRequestDetail, ChangeRequestRef, ChangeStats, ChangedFile,
    ChangedFiles, Check, CheckConclusion, CheckStatus, CheckoutSource, Checks, Comment,
    FileRevisions, FileStatus, ListQuery, MergeMethod, Mergeable, Page, Permissions, Person,
    RepoRef, Repository, Review, ReviewDecision, ReviewVerdict, Reviewer, ReviewerOutcome,
    SearchQuery, SearchResult, Side, StateFilter, Thread, Viewer,
};

pub(super) const PULLS: &str = "pulls";
pub(super) const ISSUES: &str = "issues";
pub(super) const COMMENTS: &str = "comments";
pub(super) const REVIEWS: &str = "reviews";
pub(super) const STATE: &str = "state";
pub(super) const SORT: &str = "sort";
pub(super) const RECENT_UPDATE: &str = "recentupdate";
pub(super) const OPEN: &str = "open";
pub(super) const CLOSED: &str = "closed";
pub(super) const ALL: &str = "all";
const FILES: &str = "files";
const COMMITS: &str = "commits";
const STATUS: &str = "status";
const COMPARE: &str = "compare";
const COMPARE_SEPARATOR: &str = "...";
const RAW: &str = "raw";
const REF: &str = "ref";
pub(super) const ACTIONS: &str = "actions";
pub(super) const RUNS: &str = "runs";
const HEAD_SHA: &str = "head_sha";
const EXCLUDE_PULL_REQUESTS: &str = "exclude_pull_requests";
const TRUE: &str = "true";
const HEAD_FILTER: &str = "head";
const DIFF_SUFFIX: &str = ".diff";
const PULL_REF: &str = "refs/pull";
const HEAD_REF: &str = "head";
const RUN_WAITING: &str = "waiting";
const TIMELINE: &str = "timeline";
const SCHEDULED_MERGE: &str = "pull_scheduled_merge";
const CANCELLED_MERGE: &str = "pull_cancel_scheduled_merge";
const STATUS_PENDING: &str = "pending";
const STATUS_SUCCESS: &str = "success";
const STATUS_FAILURE: &str = "failure";
const STATUS_ERROR: &str = "error";
const STATUS_WARNING: &str = "warning";
const STATUS_SKIPPED: &str = "skipped";
const FILE_ADDED: &str = "added";
const FILE_DELETED: &str = "deleted";
const FILE_REMOVED: &str = "removed";
const FILE_RENAMED: &str = "renamed";
const FILE_COPIED: &str = "copied";
const STYLE_MERGE: &str = "merge";
const STYLE_REBASE: &str = "rebase";
pub(super) const STYLE_REBASE_MERGE: &str = "rebase-merge";
const STYLE_SQUASH: &str = "squash";
pub(super) const MAX_SIDE_BYTES: usize = 1024 * 1024;
const MAX_DIFF_BYTES: usize = 16 * 1024 * 1024;
/// Both products list no more than 3000 files of a pull request.
const MAX_FILE_PAGES: usize = 60;
/// As git decides: a NUL among the first bytes makes a file binary.
const BINARY_SNIFF_BYTES: usize = 8000;
const SECTION_BREAK: &str = "\ndiff --git ";
const SECTION_START: &str = "diff --git ";
const HUNK_MARK: &str = "@@";
const NEW_PATH_MARK: &str = "+++ b/";
const OLD_PATH_MARK: &str = "--- a/";
const RENAME_MARK: &str = "rename to ";
const OLD_HEADER_MARK: &str = "a/";
const NEW_HEADER_MARK: &str = " b/";
const BINARY_MARKS: [&str; 2] = ["Binary files ", "GIT binary patch"];
const PATH_END: char = '\t';
const REVISION_SEPARATOR: &[u8] = b"\n";
const REVISION_BYTES: usize = 8;
pub(super) const NOT_CHANGED: &str = "is not changed in this pull request";

impl ChangeRequests for Forge {
    fn repository(
        &self,
        connection: &Connection,
        repo: &RepoRef,
    ) -> Result<Repository, IntegrationError> {
        let found: RepoReply = Api::new(connection)?.get(&repo_path(repo, &[])?, &[])?;
        Ok(Repository {
            can_create: found
                .permissions
                .as_ref()
                .is_none_or(|permissions| permissions.writes()),
            clone_urls: Some(found.clone_urls()),
            default_branch: found.default_branch,
        })
    }

    fn list(
        &self,
        connection: &Connection,
        repo: &RepoRef,
        query: &ListQuery,
    ) -> Result<Page<ChangeRequest>, IntegrationError> {
        let api = Api::new(connection)?;
        let segments = repo_path(repo, &[PULLS])?;
        let mut params = vec![
            (
                STATE,
                match query.state {
                    StateFilter::Open => OPEN,
                    StateFilter::Closed => CLOSED,
                    StateFilter::All => ALL,
                },
            ),
            (SORT, RECENT_UPDATE),
        ];
        match (query.branch.as_deref(), self.flavor) {
            (Some(branch), Flavor::Forgejo) => params.push((HEAD_FILTER, branch)),
            (Some(branch), Flavor::Gitea) => {
                let (found, _) = api.pages::<PullRequest>(&segments, &params, MAX_PAGES)?;
                return Ok(Page {
                    items: found
                        .iter()
                        .filter(|pull| pull.head.name == branch)
                        .map(PullRequest::summary)
                        .collect(),
                    next_cursor: None,
                });
            }
            (None, _) => {}
        }
        let page = cursor_page(query.cursor.as_deref())?;
        let found = api.page::<PullRequest>(&segments, &params, page, PAGE_SIZE)?;
        let more = found.more(page * found.items.len());
        Ok(Page {
            items: found.items.iter().map(PullRequest::summary).collect(),
            next_cursor: more.then(|| (page + 1).to_string()),
        })
    }

    fn get(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
    ) -> Result<ChangeRequestDetail, IntegrationError> {
        let api = Api::new(connection)?;
        let pull = pull(&api, change)?;
        let viewer = api.viewer()?;
        let server = version::server(&api, self.flavor)?;
        let repo = base_repository(&api, &change.repo, &pull)?;
        let number = change.number.to_string();
        let mut comments_list: Vec<Comment> = api
            .get::<Vec<IssueComment>>(&repo_path(&change.repo, &[ISSUES, &number, COMMENTS])?, &[])?
            .into_iter()
            .map(|comment| comment.into_comment(Some(&viewer)))
            .collect();
        with_reactions(
            &api,
            &change.repo,
            comments_list.iter_mut().collect(),
            &viewer,
            self.policy.max_in_flight,
        );
        let reactions = reactions_at(
            &api,
            &repo_path(&change.repo, &[ISSUES, &number, REACTIONS])?,
            &viewer,
        );
        let (reviews, _) = api.pages::<PullReview>(
            &repo_path(&change.repo, &[PULLS, &number, REVIEWS])?,
            &[],
            MAX_PAGES,
        )?;
        let (reviewers, review_decision) = reviewers(&pull, &reviews, owner(&change.repo));
        let checks = combined_status(&api, &change.repo, &pull.head.sha)
            .ok()
            .and_then(|status| checks_summary(&status.state));
        let open = pull.open();
        let behind_by = open.then(|| behind_by(&api, &change.repo, &pull)).flatten();
        let writes = repo
            .permissions
            .as_ref()
            .is_some_and(|permissions| permissions.writes());
        let is_author = is(pull.user.as_ref(), &viewer);
        let comment = !pull.is_locked || writes;
        let can_update = writes || is_author;
        let auto_merge = if open {
            scheduled_merge(&api, change, &repo)
        } else {
            None
        };
        let mut summary = pull.summary();
        summary.checks = checks;
        summary.review_decision = review_decision;
        Ok(ChangeRequestDetail {
            summary,
            body: pull.body.clone().unwrap_or_default(),
            mergeable: mergeable(&pull),
            permissions: Permissions {
                comment,
                review: comment,
                merge: writes && open,
                resolve: server.resolves() && can_update,
                close: can_update,
            },
            viewer: Viewer {
                can_update,
                can_merge: writes && open,
                can_triage: writes,
                can_update_branch: writes && open,
                can_delete_branch: writes && !open && pull.same_repository(),
                can_approve_workflows: server.approves_runs()
                    && writes
                    && open
                    && !pull.same_repository(),
                is_author,
            },
            reactions,
            reviewers,
            auto_merge,
            auto_merge_allowed: writes && open,
            merge_queue: false,
            behind_by,
            merge_methods: Some(merge_methods(&repo)),
            verdicts: is_author.then(|| vec![ReviewVerdict::Comment]),
            comments_list,
            reviews: reviews
                .iter()
                .filter(|review| review.published())
                .map(review_of)
                .collect(),
        })
    }

    fn checks(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
    ) -> Result<Checks, IntegrationError> {
        let api = Api::new(connection)?;
        let pull = pull(&api, change)?;
        let mut checks: Vec<Check> = combined_status(&api, &change.repo, &pull.head.sha)?
            .statuses
            .unwrap_or_default()
            .into_iter()
            .map(status_check)
            .collect();
        if version::server(&api, self.flavor)?.approves_runs() {
            checks.extend(waiting_checks(&api, &change.repo, &pull.head.sha)?);
        }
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
        let pull = pull(&api, change)?;
        let (files, truncated) = changed_files(&api, change)?;
        let sections = diff_sections(&api, change);
        Ok(ChangedFiles {
            items: files
                .iter()
                .map(|file| changed_file(file, &sections, &pull.head.sha))
                .collect(),
            truncated,
        })
    }

    fn file_revisions(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        path: &str,
    ) -> Result<FileRevisions, IntegrationError> {
        let api = Api::new(connection)?;
        let file = changed_file_at(&api, change, path)?;
        let read_side = |side: Side| match file.side(side) {
            Some((path, commit)) => read(&api, &change.repo, path, commit),
            None => Ok(Fetched::Absent),
        };
        let old_side = read_side(Side::Old)?;
        let new_side = read_side(Side::New)?;
        let file = file.file;
        let binary = file.binary
            || matches!(old_side, Fetched::Binary(_))
            || matches!(new_side, Fetched::Binary(_));
        let too_large =
            matches!(old_side, Fetched::TooLarge) || matches!(new_side, Fetched::TooLarge);
        let old_size = old_side.size();
        let new_size = new_side.size();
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

    /// Every published review's line comments, grouped into one thread per
    /// line they point at, as both products show them.
    fn threads(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
    ) -> Result<Vec<Thread>, IntegrationError> {
        let api = Api::new(connection)?;
        let pull = pull(&api, change)?;
        let viewer = api.viewer()?;
        let server = version::server(&api, self.flavor)?;
        let repo = base_repository(&api, &change.repo, &pull)?;
        let writes = repo
            .permissions
            .as_ref()
            .is_some_and(|permissions| permissions.writes());
        let can_reply = server.replies() && (!pull.is_locked || writes);
        let can_resolve = server.resolves() && (writes || is(pull.user.as_ref(), &viewer));
        let number = change.number.to_string();
        let (reviews, _) = api.pages::<PullReview>(
            &repo_path(&change.repo, &[PULLS, &number, REVIEWS])?,
            &[],
            MAX_PAGES,
        )?;
        let mut comments: Vec<(ReviewComment, bool)> = Vec::new();
        for review in reviews
            .iter()
            .filter(|review| review.published() && review.comments_count > 0)
        {
            let id = review.id.to_string();
            let found: Vec<ReviewComment> = api.get(
                &repo_path(&change.repo, &[PULLS, &number, REVIEWS, &id, COMMENTS])?,
                &[],
            )?;
            let outdated = !review.commit_id.is_empty() && review.commit_id != pull.head.sha;
            comments.extend(found.into_iter().map(|comment| (comment, outdated)));
        }
        comments.sort_by_key(|(comment, _)| (comment.created_at, comment.id));
        let mut threads: Vec<((String, Side, u64, u64), Thread)> = Vec::new();
        for (comment, outdated) in comments {
            let (side, start) = if comment.position > 0 {
                (Side::New, comment.position)
            } else {
                (Side::Old, comment.original_position)
            };
            let extra = comment.extra_lines_count;
            let key = (comment.path.clone(), side, start, extra);
            if let Some((_, thread)) = threads.iter_mut().find(|(known, _)| *known == key) {
                thread.comments.push(comment.into_comment(Some(&viewer)));
                continue;
            }
            let thread = Thread {
                id: comment.id.to_string(),
                path: comment.path.clone(),
                line: (start > 0).then_some(start + extra),
                start_line: (start > 0 && extra > 0).then_some(start),
                side,
                resolved: comment.resolver.is_some(),
                outdated,
                can_resolve,
                can_reply,
                comments: vec![comment.into_comment(Some(&viewer))],
            };
            threads.push((key, thread));
        }
        let mut threads: Vec<Thread> = threads.into_iter().map(|(_, thread)| thread).collect();
        with_reactions(
            &api,
            &change.repo,
            threads
                .iter_mut()
                .flat_map(|thread| thread.comments.iter_mut())
                .collect(),
            &viewer,
            self.policy.max_in_flight,
        );
        Ok(threads)
    }

    fn checkout_source(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
    ) -> Result<CheckoutSource, IntegrationError> {
        let pull = pull(&Api::new(connection)?, change)?;
        Ok(CheckoutSource {
            fetch_ref: format!("{PULL_REF}/{}/{HEAD_REF}", change.number),
            same_repository: pull.same_repository(),
            head_sha: pull.head.sha,
            head_ref: pull.head.name,
        })
    }

    fn search_change_requests(
        &self,
        connection: &Connection,
        query: &SearchQuery,
    ) -> Result<SearchResult, IntegrationError> {
        search::search(&Api::new(connection)?, query, self.policy.max_in_flight)
    }

    fn stats(
        &self,
        connection: &Connection,
        changes: &[ChangeRequestRef],
    ) -> Result<Vec<ChangeStats>, IntegrationError> {
        search::stats(&Api::new(connection)?, changes, self.policy.max_in_flight)
    }
}

/// A file a pull request changes, and the commits its sides are read at.
pub(super) struct ChangedAt {
    pub file: ChangedFile,
    base: String,
    head: String,
}

impl ChangedAt {
    /// The path and commit `side` is read at, `None` when the file is
    /// absent there: the old at the base of the diff under its earlier
    /// path, the new at the head.
    pub fn side(&self, side: Side) -> Option<(&str, &str)> {
        match (side, self.file.status) {
            (Side::Old, FileStatus::Added) | (Side::New, FileStatus::Removed) => None,
            (Side::Old, _) => Some((
                self.file
                    .previous_path
                    .as_deref()
                    .unwrap_or(&self.file.path),
                &self.base,
            )),
            (Side::New, _) => Some((&self.file.path, &self.head)),
        }
    }
}

/// The file at `path` as `change` changes it, refused unless it does.
pub(super) fn changed_file_at(
    api: &Api<'_>,
    change: &ChangeRequestRef,
    path: &str,
) -> Result<ChangedAt, IntegrationError> {
    path_segments(path)?;
    let pull = pull(api, change)?;
    let (files, _) = changed_files(api, change)?;
    let file = files
        .iter()
        .find(|file| file.filename == path)
        .map(|file| changed_file(file, &HashMap::new(), &pull.head.sha))
        .ok_or_else(|| IntegrationError::NotFound(format!("{path} {NOT_CHANGED}")))?;
    Ok(ChangedAt {
        file,
        base: pull.merge_base.unwrap_or(pull.base.sha),
        head: pull.head.sha,
    })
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

/// What one file's part of the pull request's diff says.
struct Section {
    revision: String,
    binary: bool,
}

pub(super) fn pull(
    api: &Api<'_>,
    change: &ChangeRequestRef,
) -> Result<PullRequest, IntegrationError> {
    let number = change.number.to_string();
    api.get(&repo_path(&change.repo, &[PULLS, &number])?, &[])
}

/// The pull request as the server holds it now, never a kept answer, for a
/// write that checks it first.
pub(super) fn fresh_pull(
    api: &Api<'_>,
    change: &ChangeRequestRef,
) -> Result<PullRequest, IntegrationError> {
    let number = change.number.to_string();
    api.get_fresh(&repo_path(&change.repo, &[PULLS, &number])?, &[])
}

/// The base repository as the pull request carries it, read on its own
/// only where the pull request left it out.
pub(super) fn base_repository(
    api: &Api<'_>,
    repo: &RepoRef,
    pull: &PullRequest,
) -> Result<RepoReply, IntegrationError> {
    match &pull.base.repo {
        Some(found) => Ok(found.clone()),
        None => api.get(&repo_path(repo, &[])?, &[]),
    }
}

pub(super) fn is(user: Option<&User>, viewer: &User) -> bool {
    user.is_some_and(|user| user.id == viewer.id)
}

/// A listing does not say whether checks block a merge, so only a draft and
/// a merge the server cannot make tell more than clean.
pub(super) fn mergeable(pull: &PullRequest) -> Mergeable {
    if !pull.open() {
        Mergeable::Unknown
    } else if pull.is_draft() {
        Mergeable::Blocked
    } else if pull.mergeable {
        Mergeable::Clean
    } else {
        Mergeable::Conflicted
    }
}

/// The ways `repo` merges, its default first. A rebase is the plain one
/// where the repository allows it, else the one with a merge commit.
pub(super) fn merge_methods(repo: &RepoReply) -> Vec<MergeMethod> {
    let mut methods: Vec<MergeMethod> = [
        (repo.allow_merge_commits, MergeMethod::Merge),
        (
            repo.allow_rebase || repo.allow_rebase_explicit,
            MergeMethod::Rebase,
        ),
        (repo.allow_squash_merge, MergeMethod::Squash),
    ]
    .into_iter()
    .filter_map(|(allowed, method)| allowed.then_some(method))
    .collect();
    let preferred = match repo.default_merge_style.as_deref() {
        Some(STYLE_MERGE) => Some(MergeMethod::Merge),
        Some(STYLE_REBASE | STYLE_REBASE_MERGE) => Some(MergeMethod::Rebase),
        Some(STYLE_SQUASH) => Some(MergeMethod::Squash),
        _ => None,
    };
    if let Some(index) =
        preferred.and_then(|preferred| methods.iter().position(|method| *method == preferred))
    {
        let method = methods.remove(index);
        methods.insert(0, method);
    }
    methods
}

/// The merge style a rebase is sent as on `repo`.
pub(super) fn rebase_style(repo: &RepoReply) -> &'static str {
    let explicit_preferred = repo.default_merge_style.as_deref() == Some(STYLE_REBASE_MERGE);
    if repo.allow_rebase && !(explicit_preferred && repo.allow_rebase_explicit) {
        STYLE_REBASE
    } else {
        STYLE_REBASE_MERGE
    }
}

pub(super) fn merge_style(repo: &RepoReply, method: MergeMethod) -> &'static str {
    match method {
        MergeMethod::Merge => STYLE_MERGE,
        MergeMethod::Squash => STYLE_SQUASH,
        MergeMethod::Rebase => rebase_style(repo),
    }
}

pub(super) fn review_of(review: &PullReview) -> Review {
    Review {
        id: review.id.to_string(),
        author: review.user.clone().map(Into::into),
        state: review.review_state(),
        body: review.body.clone(),
        submitted_at: review.submitted_at,
        reactions: Vec::new(),
    }
}

/// Everyone asked to review or who reviewed, never the author, with each
/// one's latest verdict. A comment does not replace a verdict.
fn reviewers(
    pull: &PullRequest,
    reviews: &[PullReview],
    owner: &str,
) -> (Vec<Reviewer>, Option<ReviewDecision>) {
    let author = pull.user.as_ref().map(|user| user.id);
    let mut reviewers: Vec<Reviewer> = Vec::new();
    let mut sorted: Vec<&PullReview> = reviews.iter().collect();
    sorted.sort_by_key(|review| review.id);
    for review in sorted {
        let Some(user) = review.user.as_ref().filter(|user| Some(user.id) != author) else {
            continue;
        };
        let outcome = match review.state.as_str() {
            _ if review.dismissed => ReviewerOutcome::Dismissed,
            REQUEST_REVIEW => ReviewerOutcome::Requested,
            APPROVED => ReviewerOutcome::Approved,
            REQUEST_CHANGES => ReviewerOutcome::ChangesRequested,
            COMMENT => ReviewerOutcome::Commented,
            _ => continue,
        };
        match reviewers
            .iter_mut()
            .find(|reviewer| !reviewer.participant.team && reviewer.participant.login == user.login)
        {
            Some(reviewer)
                if outcome != ReviewerOutcome::Commented
                    || reviewer.outcome == ReviewerOutcome::Requested =>
            {
                reviewer.outcome = outcome;
            }
            Some(_) => {}
            None => reviewers.push(Reviewer {
                participant: user.clone().into(),
                outcome,
            }),
        }
    }
    for user in pull.requested_reviewers.iter().flatten() {
        if !reviewers
            .iter()
            .any(|reviewer| !reviewer.participant.team && reviewer.participant.login == user.login)
        {
            reviewers.push(Reviewer {
                participant: user.clone().into(),
                outcome: ReviewerOutcome::Requested,
            });
        }
    }
    reviewers.extend(
        pull.requested_reviewers_teams
            .iter()
            .flatten()
            .map(|team| Reviewer {
                participant: team_participant(team, owner),
                outcome: ReviewerOutcome::Requested,
            }),
    );
    let any = |wanted: ReviewerOutcome| reviewers.iter().any(|reviewer| reviewer.outcome == wanted);
    let decision = if any(ReviewerOutcome::ChangesRequested) {
        Some(ReviewDecision::ChangesRequested)
    } else if any(ReviewerOutcome::Approved) {
        Some(ReviewDecision::Approved)
    } else if any(ReviewerOutcome::Requested) {
        Some(ReviewDecision::ReviewRequired)
    } else {
        None
    };
    (reviewers, decision)
}

fn combined_status(
    api: &Api<'_>,
    repo: &RepoRef,
    sha: &str,
) -> Result<CombinedStatus, IntegrationError> {
    api.get(&repo_path(repo, &[COMMITS, sha, STATUS])?, &[])
}

/// How many commits the base has that the head lacks. A comparison the
/// server cannot make leaves it unknown.
fn behind_by(api: &Api<'_>, repo: &RepoRef, pull: &PullRequest) -> Option<u64> {
    let range = format!("{}{COMPARE_SEPARATOR}{}", pull.head.sha, pull.base.sha);
    let segments = repo_path(repo, &[COMPARE, &range]).ok()?;
    match api.get::<Compare>(&segments, &[]) {
        Ok(compare) => Some(compare.total_commits),
        Err(error) => {
            tracing::debug!(%error, "how far behind its base a pull request is stays unknown");
            None
        }
    }
}

fn status_check(status: CommitStatus) -> Check {
    let done = |conclusion| (CheckStatus::Completed, Some(conclusion));
    let (state, conclusion) = match status.status.as_str() {
        STATUS_SUCCESS => done(CheckConclusion::Success),
        STATUS_FAILURE | STATUS_ERROR => done(CheckConclusion::Failure),
        STATUS_WARNING => done(CheckConclusion::Neutral),
        STATUS_SKIPPED => done(CheckConclusion::Skipped),
        STATUS_PENDING => (CheckStatus::InProgress, None),
        _ => (CheckStatus::Queued, None),
    };
    Check {
        name: status.context,
        status: state,
        conclusion,
        url: status.target_url.filter(|url| !url.is_empty()),
        started_at: status.created_at,
        completed_at: status
            .updated_at
            .filter(|_| state == CheckStatus::Completed),
        summary: status.description.filter(|text| !text.is_empty()),
    }
}

/// The head's workflow runs that wait for someone to approve them as
/// checks. Where the server cannot list runs, there are none.
fn waiting_checks(
    api: &Api<'_>,
    repo: &RepoRef,
    sha: &str,
) -> Result<Vec<Check>, IntegrationError> {
    let runs = match waiting_runs(api, repo, sha) {
        Ok(runs) => runs,
        Err(error @ (IntegrationError::Unauthorized(_) | IntegrationError::RateLimited { .. })) => {
            return Err(error);
        }
        Err(error) => {
            tracing::debug!(%error, "workflow runs unknown");
            return Ok(Vec::new());
        }
    };
    Ok(runs
        .into_iter()
        .map(|run| Check {
            name: if run.display_title.is_empty() {
                run.path
            } else {
                run.display_title
            },
            status: CheckStatus::Queued,
            conclusion: Some(CheckConclusion::ActionRequired),
            url: run.html_url,
            started_at: run.created_at,
            completed_at: None,
            summary: None,
        })
        .collect())
}

/// The workflow runs of commit `sha` that wait for someone to approve them.
pub(super) fn waiting_runs(
    api: &Api<'_>,
    repo: &RepoRef,
    sha: &str,
) -> Result<Vec<WorkflowRun>, IntegrationError> {
    let found = api.get_fresh::<WorkflowRuns>(
        &repo_path(repo, &[ACTIONS, RUNS])?,
        &[(HEAD_SHA, sha), (EXCLUDE_PULL_REQUESTS, TRUE)],
    )?;
    Ok(found
        .workflow_runs
        .into_iter()
        .filter(|run| run.status == RUN_WAITING && (run.head_sha.is_empty() || run.head_sha == sha))
        .collect())
}

/// Whether a merge waits for the head's checks, as the last time someone
/// scheduled or cancelled one says. The timeline does not say which method
/// it merges with, so it is the repository's first. Where the timeline
/// cannot be read, none waits.
fn scheduled_merge(
    api: &Api<'_>,
    change: &ChangeRequestRef,
    repo: &RepoReply,
) -> Option<AutoMerge> {
    let number = change.number.to_string();
    let events = repo_path(&change.repo, &[ISSUES, &number, TIMELINE])
        .and_then(|segments| api.pages::<TimelineEvent>(&segments, &[], MAX_PAGES));
    let (events, _) = match events {
        Ok(found) => found,
        Err(error) => {
            tracing::debug!(%error, "scheduled merge unknown");
            return None;
        }
    };
    let last = events
        .into_iter()
        .rfind(|event| [SCHEDULED_MERGE, CANCELLED_MERGE].contains(&event.kind.as_str()))?;
    (last.kind == SCHEDULED_MERGE).then(|| AutoMerge {
        method: merge_methods(repo)
            .first()
            .copied()
            .unwrap_or(MergeMethod::Merge),
        enabled_by: last.user.map(Person::from),
    })
}

fn changed_files(
    api: &Api<'_>,
    change: &ChangeRequestRef,
) -> Result<(Vec<ChangedFileReply>, bool), IntegrationError> {
    let number = change.number.to_string();
    api.pages(
        &repo_path(&change.repo, &[PULLS, &number, FILES])?,
        &[],
        MAX_FILE_PAGES,
    )
}

fn changed_file(
    file: &ChangedFileReply,
    sections: &HashMap<String, Section>,
    head_sha: &str,
) -> ChangedFile {
    let status = match file.status.as_str() {
        FILE_ADDED => FileStatus::Added,
        FILE_DELETED | FILE_REMOVED => FileStatus::Removed,
        FILE_RENAMED => FileStatus::Renamed,
        FILE_COPIED => FileStatus::Copied,
        _ => FileStatus::Modified,
    };
    let section = sections.get(&file.filename);
    let additions = file.additions.to_string();
    let deletions = file.deletions.to_string();
    ChangedFile {
        path: file.filename.clone(),
        previous_path: file
            .previous_filename
            .clone()
            .filter(|previous| !previous.is_empty() && *previous != file.filename),
        status,
        additions: file.additions,
        deletions: file.deletions,
        binary: section.is_some_and(|section| section.binary),
        revision: Some(section.map_or_else(
            || {
                digest(&[
                    &file.filename,
                    &file.status,
                    &additions,
                    &deletions,
                    head_sha,
                ])
            },
            |section| section.revision.clone(),
        )),
    }
}

/// Each file's part of the pull request's diff, by its path. A diff the
/// server does not give leaves every file to the fallback revision.
fn diff_sections(api: &Api<'_>, change: &ChangeRequestRef) -> HashMap<String, Section> {
    let diff_name = format!("{}{DIFF_SUFFIX}", change.number);
    let diff = repo_path(&change.repo, &[PULLS, &diff_name])
        .and_then(|segments| api.raw(&segments, &[], MAX_DIFF_BYTES));
    match diff {
        Ok(Raw::Content(bytes)) => sections(&String::from_utf8_lossy(&bytes)),
        Ok(Raw::Missing | Raw::TooLarge) => HashMap::new(),
        Err(error) => {
            tracing::debug!(%error, "pull request diff unknown");
            HashMap::new()
        }
    }
}

fn sections(diff: &str) -> HashMap<String, Section> {
    diff.strip_prefix(SECTION_START)
        .unwrap_or(diff)
        .split(SECTION_BREAK)
        .filter_map(|section| {
            let path = section_path(section)?;
            Some((
                path.to_owned(),
                Section {
                    revision: digest(&[path, section]),
                    binary: section
                        .lines()
                        .any(|line| BINARY_MARKS.iter().any(|mark| line.starts_with(mark))),
                },
            ))
        })
        .collect()
}

/// The new path a section of a diff is about: its `+++` line, the target of
/// a rename, the old path of a deleted file, else its `diff --git` header.
fn section_path(section: &str) -> Option<&str> {
    let header = section.lines().next()?;
    let mut old = None;
    for line in section
        .lines()
        .skip(1)
        .take_while(|line| !line.starts_with(HUNK_MARK))
    {
        if let Some(path) = line.strip_prefix(NEW_PATH_MARK) {
            return Some(path.trim_end_matches(PATH_END));
        }
        if let Some(path) = line.strip_prefix(RENAME_MARK) {
            return Some(path);
        }
        if let Some(path) = line.strip_prefix(OLD_PATH_MARK) {
            old = Some(path.trim_end_matches(PATH_END));
        }
    }
    old.or_else(|| {
        let rest = header.strip_prefix(OLD_HEADER_MARK)?;
        let length = rest.len().checked_sub(NEW_HEADER_MARK.len())? / 2;
        let (old, new) = (
            rest.get(..length)?,
            rest.get(length..)?.strip_prefix(NEW_HEADER_MARK)?,
        );
        (old == new).then_some(new)
    })
}

fn digest(parts: &[&str]) -> String {
    let mut digest = Sha256::new();
    for part in parts {
        digest.update(part.as_bytes());
        digest.update(REVISION_SEPARATOR);
    }
    digest
        .finalize()
        .iter()
        .take(REVISION_BYTES)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn read(
    api: &Api<'_>,
    repo: &RepoRef,
    path: &str,
    commit: &str,
) -> Result<Fetched, IntegrationError> {
    let mut rest = vec![RAW];
    rest.extend(path_segments(path)?);
    Ok(
        match api.raw(&repo_path(repo, &rest)?, &[(REF, commit)], MAX_SIDE_BYTES)? {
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
