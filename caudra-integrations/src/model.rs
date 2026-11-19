//! What the services answer, in the shapes the web UI reads. Every optional
//! field serializes as `null`, never omitted.

mod branches;
mod collaboration;
mod discovery;

use std::fmt;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

pub use branches::{
    AutoMergeChange, BranchUpdate, CheckoutSource, ExpectedHead, MAX_VIEWED_PATHS, UpdateMethod,
    ViewedChange, ViewedFile, ViewedState,
};
pub use collaboration::{
    AutoMerge, ChangeRequestEdit, Label, LabelChange, Listing, Participant, Reaction,
    ReactionChange, ReactionGroup, Reviewer, ReviewerChange, ReviewerOutcome, ReviewerTarget,
    Viewer,
};
pub use discovery::{
    ChangeStats, ChecksFilter, CloneUrls, DEFAULT_SEARCH_LIMIT, Involvement, MAX_SEARCH_LIMIT,
    MAX_SEARCH_REPOS, MAX_SEARCH_VALUE_CHARS, MAX_SEARCH_VALUES, MAX_STATS, NewRepository, Owner,
    OwnerKind, Reference, ReferenceKind, ReferenceState, RepoError, RepositorySummary,
    ReviewFilter, SearchEntry, SearchQuery, SearchResult, SearchState, StatsQuery,
};

use crate::IntegrationError;

const PATH_SEPARATOR: char = '/';
const CURRENT_DIRECTORY: &str = ".";
const PARENT_DIRECTORY: &str = "..";
const REPO_PUNCTUATION: &[u8] = b"-_.";
const MAX_REPO_PATH_BYTES: usize = 512;
const INVALID_REPO: &str = "Repo must be a remote path such as owner/name";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Person {
    pub login: String,
    pub name: Option<String>,
    pub url: Option<String>,
}

/// Who a credential signs in as.
pub type Account = Person;

/// A repository's path on its host, such as `owner/name`, as the node read it
/// from a remote's URL.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RepoRef(String);

impl RepoRef {
    pub fn parse(path: &str) -> Result<Self, IntegrationError> {
        let valid = !path.is_empty()
            && path.len() <= MAX_REPO_PATH_BYTES
            && path.split(PATH_SEPARATOR).all(|segment| {
                !segment.is_empty()
                    && segment != CURRENT_DIRECTORY
                    && segment != PARENT_DIRECTORY
                    && segment.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || REPO_PUNCTUATION.contains(&byte)
                    })
            });
        if valid {
            Ok(Self(path.to_owned()))
        } else {
            Err(IntegrationError::Invalid(INVALID_REPO.to_owned()))
        }
    }

    pub fn segments(&self) -> impl Iterator<Item = &str> {
        self.0.split(PATH_SEPARATOR)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for RepoRef {
    type Error = IntegrationError;

    fn try_from(path: String) -> Result<Self, Self::Error> {
        Self::parse(&path)
    }
}

impl From<RepoRef> for String {
    fn from(repo: RepoRef) -> Self {
        repo.0
    }
}

impl fmt::Display for RepoRef {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// One change request in a repository.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ChangeRequestRef {
    pub repo: RepoRef,
    pub number: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StateFilter {
    #[default]
    Open,
    Closed,
    All,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListQuery {
    pub state: StateFilter,
    /// Only the change requests from this head branch.
    pub branch: Option<String>,
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeRequestState {
    Open,
    Closed,
    Merged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChecksSummary {
    Pending,
    Success,
    Failure,
    Neutral,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewDecision {
    Approved,
    ChangesRequested,
    ReviewRequired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeRequest {
    pub number: u64,
    pub title: String,
    pub url: String,
    pub state: ChangeRequestState,
    pub draft: bool,
    pub author: Option<Person>,
    pub head_ref: String,
    pub head_sha: String,
    pub base_ref: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub comments: u64,
    pub checks: Option<ChecksSummary>,
    pub review_decision: Option<ReviewDecision>,
    pub additions: Option<u64>,
    pub deletions: Option<u64>,
    pub changed_files: Option<u64>,
    pub labels: Vec<Label>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mergeable {
    Clean,
    Blocked,
    Conflicted,
    Behind,
    Unknown,
}

/// What the signed-in account may do to one change request, so the web UI
/// hides what the service would refuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Permissions {
    pub comment: bool,
    pub review: bool,
    pub merge: bool,
    pub resolve: bool,
    pub close: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comment {
    pub id: String,
    pub author: Option<Person>,
    pub body: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub url: Option<String>,
    /// Whether the signed-in account may edit or delete it.
    pub can_edit: bool,
    pub reactions: Vec<ReactionGroup>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewState {
    Approved,
    ChangesRequested,
    Commented,
    Dismissed,
    Pending,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Review {
    pub id: String,
    pub author: Option<Person>,
    pub state: ReviewState,
    pub body: String,
    pub submitted_at: Option<Timestamp>,
    pub reactions: Vec<ReactionGroup>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeRequestDetail {
    #[serde(flatten)]
    pub summary: ChangeRequest,
    pub body: String,
    pub mergeable: Mergeable,
    pub permissions: Permissions,
    pub viewer: Viewer,
    /// On the description.
    pub reactions: Vec<ReactionGroup>,
    pub reviewers: Vec<Reviewer>,
    pub auto_merge: Option<AutoMerge>,
    /// Whether the repository lets auto-merge be armed.
    pub auto_merge_allowed: bool,
    /// Whether merging goes through the repository's merge queue.
    pub merge_queue: bool,
    /// How many commits the base has that the head lacks, where known.
    pub behind_by: Option<u64>,
    /// The merge methods this repository allows, or `None` for every one
    /// the descriptor names.
    pub merge_methods: Option<Vec<MergeMethod>>,
    /// The review verdicts this change request accepts, or `None` for all.
    pub verdicts: Option<Vec<ReviewVerdict>>,
    /// Top-level conversation comments, oldest first.
    pub comments_list: Vec<Comment>,
    /// Oldest first.
    pub reviews: Vec<Review>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Queued,
    InProgress,
    Completed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckConclusion {
    Success,
    Failure,
    Neutral,
    Cancelled,
    Skipped,
    TimedOut,
    ActionRequired,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Checks {
    /// Commit used to query the checks, or identified by the returned pipeline itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tested_sha: Option<String>,
    pub items: Vec<Check>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Check {
    pub name: String,
    pub status: CheckStatus,
    pub conclusion: Option<CheckConclusion>,
    pub url: Option<String>,
    pub started_at: Option<Timestamp>,
    pub completed_at: Option<Timestamp>,
    pub summary: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileStatus {
    Added,
    Modified,
    Removed,
    Renamed,
    Copied,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChangedFile {
    pub path: String,
    pub previous_path: Option<String>,
    pub status: FileStatus,
    pub additions: u64,
    pub deletions: u64,
    pub binary: bool,
    /// An opaque id of the head side that changes whenever the file's
    /// change does, so a viewed mark can go stale.
    pub revision: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChangedFiles {
    pub items: Vec<ChangedFile>,
    /// The service lists no more files than its own cap.
    pub truncated: bool,
}

/// Both sides of one changed file: the old at the merge base, the new at the
/// head. A side is `None` when the file does not exist there, is binary, or
/// is past the size cap.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileRevisions {
    pub path: String,
    pub old: Option<String>,
    pub new: Option<String>,
    pub binary: bool,
    pub too_large: bool,
    /// The old side's size in bytes, `None` when it is absent or unknown.
    pub old_size: Option<u64>,
    pub new_size: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Old,
    New,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Thread {
    pub id: String,
    pub path: String,
    pub line: Option<u64>,
    pub start_line: Option<u64>,
    pub side: Side,
    pub resolved: bool,
    pub outdated: bool,
    pub can_resolve: bool,
    pub can_reply: bool,
    pub comments: Vec<Comment>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewVerdict {
    Approve,
    RequestChanges,
    Comment,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct DraftComment {
    pub path: String,
    pub line: u64,
    pub side: Side,
    pub start_line: Option<u64>,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ReviewSubmission {
    pub verdict: ReviewVerdict,
    pub body: String,
    pub comments: Vec<DraftComment>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeMethod {
    Merge,
    Squash,
    Rebase,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct MergeSubmission {
    pub method: MergeMethod,
    pub title: Option<String>,
    pub message: Option<String>,
    /// The head the user reviewed; the merge is refused when it moved.
    pub expected_head_sha: String,
}

/// A change request to open from `head` into `base`, both branches of the
/// same repository.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NewChangeRequest {
    pub head: String,
    pub base: String,
    pub title: String,
    pub body: String,
    pub draft: bool,
}

/// What a repository offers someone about to open a change request in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Repository {
    pub default_branch: String,
    /// Whether the credential may open change requests from its branches.
    pub can_create: bool,
    pub clone_urls: Option<CloneUrls>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetState {
    Open,
    Closed,
    Ready,
    Draft,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Issue {
    /// How the service names the issue, such as `PROJ-12` or `octo/hello#12`.
    pub key: String,
    pub title: String,
    pub url: String,
    /// The service's own status name, such as "In Progress" or "open".
    pub state: String,
    /// Closed or resolved.
    pub done: bool,
    /// The service's issue type, such as "Bug", where it has one.
    pub kind: Option<String>,
    pub assignee: Option<Person>,
    pub updated_at: Timestamp,
    pub labels: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IssueDetail {
    #[serde(flatten)]
    pub issue: Issue,
    /// Markdown.
    pub body: String,
    pub reporter: Option<Person>,
    pub created_at: Timestamp,
    /// Oldest first.
    pub comments_list: Vec<Comment>,
}

#[cfg(test)]
mod tests {
    use serde::de::DeserializeOwned;
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::*;

    #[test_case("octo/hello-world", true; "owner_and_name")]
    #[test_case("group/sub.group/project_1", true; "nested")]
    #[test_case("", false; "empty")]
    #[test_case("octo//name", false; "empty_segment")]
    #[test_case("octo/../name", false; "traversal")]
    #[test_case("octo/name?x=1", false; "query")]
    #[test_case("octo/na me", false; "space")]
    fn only_a_plain_remote_path_is_a_repo(path: &str, valid: bool) {
        assert_eq!(RepoRef::parse(path).is_ok(), valid);
    }

    const WHEN: &str = "2026-01-02T03:04:05Z";
    const REPO: &str = "octo/hello";
    const HEAD: &str = "c0ffee";

    fn round_trips<T: Serialize + DeserializeOwned>(shape: &Value) {
        let parsed: T = serde_json::from_value(shape.clone()).unwrap();
        assert_eq!(&serde_json::to_value(parsed).unwrap(), shape);
    }

    fn reactions() -> Value {
        json!([{ "reaction": "thumbs_up", "count": 2, "viewer_reacted": true, "users": ["octo", "ada"] }])
    }

    fn summary() -> Value {
        json!({
            "number": 7, "title": "Add a thing", "url": "https://github.com/octo/hello/pull/7",
            "state": "open", "draft": false, "author": { "login": "octo", "name": null, "url": null },
            "head_ref": "feature", "head_sha": HEAD, "base_ref": "main",
            "created_at": WHEN, "updated_at": WHEN, "comments": 1, "checks": "pending",
            "review_decision": "review_required", "additions": 3, "deletions": 1, "changed_files": 2,
            "labels": [{ "name": "bug", "color": "d73a4a", "description": null }],
        })
    }

    fn detail() -> Value {
        let mut detail = summary();
        let extra = json!({
            "body": "Text", "mergeable": "behind",
            "permissions": { "comment": true, "review": true, "merge": true, "resolve": true, "close": true },
            "viewer": {
                "can_update": true, "can_merge": true, "can_triage": true, "can_update_branch": true,
                "can_delete_branch": false, "can_approve_workflows": false, "is_author": false,
            },
            "reactions": reactions(),
            "reviewers": [
                { "login": "ada", "name": "Ada", "team": false, "outcome": "approved" },
                { "login": "octo/core", "name": null, "team": true, "outcome": "requested" },
            ],
            "auto_merge": { "method": "squash", "enabled_by": null },
            "auto_merge_allowed": true, "merge_queue": false, "behind_by": 3,
            "merge_methods": ["squash"], "verdicts": null,
            "comments_list": [{
                "id": "IC_1", "author": null, "body": "Hi", "created_at": WHEN, "updated_at": WHEN,
                "url": null, "can_edit": true, "reactions": reactions(),
            }],
            "reviews": [{
                "id": "PRR_1", "author": null, "state": "approved", "body": "", "submitted_at": WHEN,
                "reactions": [],
            }],
        });
        detail
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        detail
    }

    fn search_entry() -> Value {
        let mut entry = summary();
        let extra = json!({ "repo": REPO, "review_requested": true, "mergeable": "conflicted" });
        entry
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        entry
    }

    fn repository_summary() -> Value {
        json!({
            "path": REPO, "description": null, "private": true, "url": "https://github.com/octo/hello",
            "clone_urls": { "https": "https://github.com/octo/hello.git", "ssh": "git@github.com:octo/hello.git" },
            "default_branch": null, "updated_at": WHEN,
        })
    }

    #[test_case(round_trips::<ChangeRequestDetail>, detail(); "change_request_detail")]
    #[test_case(round_trips::<ChangeRequestEdit>, json!({ "title": "New", "body": null }); "edit")]
    #[test_case(round_trips::<ReactionChange>, json!({ "subject": null, "reaction": "rocket", "on": true }); "reaction_change")]
    #[test_case(round_trips::<Listing<Participant>>, json!({ "items": [{ "login": "ada", "name": null, "team": false }], "truncated": true }); "reviewer_candidates")]
    #[test_case(round_trips::<ReviewerChange>, json!({ "add": [{ "login": "octo/core", "team": true }], "remove": [] }); "reviewer_change")]
    #[test_case(round_trips::<Listing<Label>>, json!({ "items": [{ "name": "bug", "color": null, "description": "Broken" }], "truncated": false }); "label_candidates")]
    #[test_case(round_trips::<LabelChange>, json!({ "add": ["bug"], "remove": ["wontfix"] }); "label_change")]
    #[test_case(round_trips::<BranchUpdate>, json!({ "method": "rebase", "expected_head_sha": HEAD }); "branch_update")]
    #[test_case(round_trips::<AutoMergeChange>, json!({ "method": null, "expected_head_sha": HEAD }); "auto_merge_off")]
    #[test_case(round_trips::<ExpectedHead>, json!({ "expected_head_sha": HEAD }); "expected_head")]
    #[test_case(round_trips::<CheckoutSource>, json!({ "fetch_ref": "refs/pull/7/head", "head_ref": "feature", "head_sha": HEAD, "same_repository": false }); "checkout_source")]
    #[test_case(round_trips::<Vec<ViewedFile>>, json!([{ "path": "a.rs", "state": "viewed" }, { "path": "b.rs", "state": "dismissed" }]); "viewed_files")]
    #[test_case(round_trips::<ViewedChange>, json!({ "paths": ["a.rs"], "viewed": false }); "viewed_change")]
    #[test_case(round_trips::<Vec<Reference>>, json!([{ "kind": "change_request", "number": 7, "title": "Add a thing", "state": "merged", "draft": false, "url": "https://github.com/octo/hello/pull/7" }]); "references")]
    #[test_case(round_trips::<RepositorySummary>, repository_summary(); "repository_summary")]
    #[test_case(round_trips::<Vec<Owner>>, json!([{ "id": "octo", "login": "octo", "name": null, "kind": "user" }, { "id": "42", "login": "team", "name": "Team", "kind": "group" }]); "owners")]
    #[test_case(round_trips::<NewRepository>, json!({ "owner": "42", "name": "hello", "private": true, "description": null }); "new_repository")]
    #[test_case(round_trips::<SearchQuery>, json!({
        "repos": [REPO], "text": "crash", "state": "merged", "involvement": "reviewing",
        "labels": ["bug"], "exclude_labels": ["wontfix"], "author": "ada", "draft": false,
        "review": "changes_requested", "checks": "failure", "cursor": null, "limit": 50,
    }); "search_query")]
    #[test_case(round_trips::<SearchResult>, json!({
        "entries": [search_entry()],
        "errors_by_repo": { "octo/gone": { "error": "Not Found", "reason": "not_found", "retry_at": null } },
        "cursor": "Y3Vyc29y",
    }); "search_result")]
    #[test_case(round_trips::<StatsQuery>, json!({ "items": [{ "repo": REPO, "number": 7 }] }); "stats_query")]
    #[test_case(round_trips::<ChangeStats>, json!({ "repo": REPO, "number": 7, "additions": 3, "deletions": null, "changed_files": 1 }); "change_stats")]
    fn a_contract_shape_round_trips(check: fn(&Value), shape: Value) {
        check(&shape);
    }

    #[test]
    fn a_search_query_fills_its_defaults() {
        let query: SearchQuery = serde_json::from_value(json!({ "repos": [REPO] })).unwrap();

        assert_eq!(
            (query.state, query.involvement, query.limit),
            (SearchState::Open, Involvement::All, DEFAULT_SEARCH_LIMIT)
        );
    }

    #[test]
    fn a_repo_that_is_not_a_plain_path_does_not_parse() {
        let parsed = serde_json::from_value::<SearchQuery>(json!({ "repos": ["octo/../x"] }));

        assert!(parsed.is_err());
    }

    #[test_case(json!({ "repos": [] }), false; "no_repos")]
    #[test_case(json!({ "repos": vec![REPO; MAX_SEARCH_REPOS + 1] }), false; "too_many_repos")]
    #[test_case(json!({ "repos": [REPO], "labels": vec!["bug"; MAX_SEARCH_VALUES] }), true; "most_values")]
    #[test_case(json!({ "repos": [REPO], "labels": vec!["bug"; MAX_SEARCH_VALUES], "author": "ada" }), false; "too_many_values")]
    #[test_case(json!({ "repos": [REPO], "text": "é".repeat(MAX_SEARCH_VALUE_CHARS) }), true; "longest_text")]
    #[test_case(json!({ "repos": [REPO], "text": "x".repeat(MAX_SEARCH_VALUE_CHARS + 1) }), false; "text_too_long")]
    #[test_case(json!({ "repos": [REPO], "limit": 0 }), false; "no_limit")]
    #[test_case(json!({ "repos": [REPO], "limit": MAX_SEARCH_LIMIT + 1 }), false; "limit_too_high")]
    fn a_search_query_is_bounded(query: Value, valid: bool) {
        let query: SearchQuery = serde_json::from_value(query).unwrap();

        assert_eq!(query.check().is_ok(), valid);
    }

    #[test_case(0, false; "empty")]
    #[test_case(MAX_STATS, true; "most")]
    #[test_case(MAX_STATS + 1, false; "too_many")]
    fn a_stats_query_is_bounded(count: usize, valid: bool) {
        let item = json!({ "repo": REPO, "number": 7 });
        let query: StatsQuery =
            serde_json::from_value(json!({ "items": vec![item; count] })).unwrap();

        assert_eq!(query.check().is_ok(), valid);
    }
}
