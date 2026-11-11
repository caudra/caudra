//! What the services answer, in the shapes the web UI reads. Every optional
//! field serializes as `null`, never omitted.

use std::fmt;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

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
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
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

impl fmt::Display for RepoRef {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// One change request in a repository.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct Permissions {
    pub comment: bool,
    pub review: bool,
    pub merge: bool,
    pub resolve: bool,
    pub close: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Comment {
    pub id: String,
    pub author: Option<Person>,
    pub body: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub url: Option<String>,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Review {
    pub id: String,
    pub author: Option<Person>,
    pub state: ReviewState,
    pub body: String,
    pub submitted_at: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChangeRequestDetail {
    #[serde(flatten)]
    pub summary: ChangeRequest,
    pub body: String,
    pub mergeable: Mergeable,
    pub permissions: Permissions,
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
}
