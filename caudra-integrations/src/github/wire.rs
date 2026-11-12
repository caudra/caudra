//! GitHub's answers as it sends them, and how each becomes the neutral model.

use jiff::Timestamp;
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::model::{
    ChangeRequest, ChangeRequestState, CheckConclusion, CheckStatus, ChecksSummary, Comment,
    FileStatus, Mergeable, Person, Review, ReviewDecision, ReviewState, Side,
};

const MESSAGE_FIELD: &str = "message";

#[derive(Deserialize)]
pub(super) struct GraphQlReply<T> {
    pub data: Option<T>,
    #[serde(default)]
    pub errors: Vec<GraphQlError>,
}

#[derive(Deserialize)]
pub(super) struct GraphQlError {
    pub message: String,
    #[serde(rename = "type")]
    pub kind: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct User {
    pub login: String,
    name: Option<String>,
    html_url: Option<String>,
}

impl From<User> for Person {
    fn from(user: User) -> Self {
        Self {
            login: user.login,
            name: user.name.filter(|name| !name.is_empty()),
            url: user.html_url,
        }
    }
}

#[derive(Deserialize)]
pub(super) struct Actor {
    login: String,
    url: Option<String>,
    name: Option<String>,
}

impl From<Actor> for Person {
    fn from(actor: Actor) -> Self {
        Self {
            login: actor.login,
            name: actor.name.filter(|name| !name.is_empty()),
            url: actor.url,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}

impl PageInfo {
    pub fn cursor(self) -> Option<String> {
        self.end_cursor.filter(|_| self.has_next_page)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Nodes<T> {
    pub page_info: PageInfo,
    pub nodes: Vec<T>,
}

#[derive(Deserialize)]
pub(super) struct NodeList<T> {
    pub nodes: Vec<T>,
}

#[derive(Deserialize)]
pub(super) struct RepositoryData<T> {
    pub repository: Option<T>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PullRequestOf<T> {
    pub pull_request: Option<T>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PullRequests {
    pub pull_requests: Nodes<Summary>,
}

#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum PullState {
    Open,
    Closed,
    Merged,
}

#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum Decision {
    Approved,
    ChangesRequested,
    ReviewRequired,
}

#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum RollupState {
    Success,
    Failure,
    Error,
    Pending,
    Expected,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
pub(super) struct Count {
    #[serde(rename = "totalCount")]
    total_count: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rollup {
    state: RollupState,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RollupCommit {
    status_check_rollup: Option<Rollup>,
}

#[derive(Deserialize)]
struct CommitNode {
    commit: RollupCommit,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Summary {
    number: u64,
    title: String,
    url: String,
    state: PullState,
    is_draft: bool,
    author: Option<Actor>,
    head_ref_name: String,
    head_ref_oid: String,
    base_ref_name: String,
    created_at: Timestamp,
    updated_at: Timestamp,
    comments: Count,
    review_decision: Option<Decision>,
    additions: Option<u64>,
    deletions: Option<u64>,
    changed_files: Option<u64>,
    commits: NodeList<CommitNode>,
}

impl From<Summary> for ChangeRequest {
    fn from(summary: Summary) -> Self {
        let checks = summary
            .commits
            .nodes
            .into_iter()
            .next_back()
            .and_then(|node| node.commit.status_check_rollup)
            .and_then(|rollup| match rollup.state {
                RollupState::Success => Some(ChecksSummary::Success),
                RollupState::Failure | RollupState::Error => Some(ChecksSummary::Failure),
                RollupState::Pending | RollupState::Expected => Some(ChecksSummary::Pending),
                RollupState::Other => None,
            });
        Self {
            number: summary.number,
            title: summary.title,
            url: summary.url,
            state: match summary.state {
                PullState::Open => ChangeRequestState::Open,
                PullState::Closed => ChangeRequestState::Closed,
                PullState::Merged => ChangeRequestState::Merged,
            },
            draft: summary.is_draft,
            author: summary.author.map(Person::from),
            head_ref: summary.head_ref_name,
            head_sha: summary.head_ref_oid,
            base_ref: summary.base_ref_name,
            created_at: summary.created_at,
            updated_at: summary.updated_at,
            comments: summary.comments.total_count,
            checks,
            review_decision: summary.review_decision.map(|decision| match decision {
                Decision::Approved => ReviewDecision::Approved,
                Decision::ChangesRequested => ReviewDecision::ChangesRequested,
                Decision::ReviewRequired => ReviewDecision::ReviewRequired,
            }),
            additions: summary.additions,
            deletions: summary.deletions,
            changed_files: summary.changed_files,
            labels: Vec::new(),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(super) enum MergeState {
    Behind,
    Blocked,
    Clean,
    Dirty,
    Draft,
    HasHooks,
    Unstable,
    #[serde(other)]
    Unknown,
}

impl From<MergeState> for Mergeable {
    fn from(state: MergeState) -> Self {
        match state {
            MergeState::Clean | MergeState::HasHooks | MergeState::Unstable => Self::Clean,
            MergeState::Blocked | MergeState::Draft => Self::Blocked,
            MergeState::Dirty => Self::Conflicted,
            MergeState::Behind => Self::Behind,
            MergeState::Unknown => Self::Unknown,
        }
    }
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(super) enum Permission {
    Admin,
    Maintain,
    Write,
    Triage,
    Read,
    #[serde(other)]
    Other,
}

impl Permission {
    pub fn writes(&self) -> bool {
        matches!(self, Self::Admin | Self::Maintain | Self::Write)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Detail {
    #[serde(flatten)]
    pub summary: Summary,
    pub body: String,
    pub locked: bool,
    pub merge_state_status: MergeState,
    pub viewer_can_update: bool,
    pub viewer_did_author: bool,
    pub conversation: Nodes<CommentNode>,
    pub reviews: Nodes<ReviewNode>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DetailRepository {
    pub viewer_permission: Option<Permission>,
    pub pull_request: Option<Detail>,
}

#[derive(Deserialize)]
pub(super) struct Conversation {
    pub conversation: Nodes<CommentNode>,
}

#[derive(Deserialize)]
pub(super) struct Reviews {
    pub reviews: Nodes<ReviewNode>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ReviewThreads {
    pub review_threads: Nodes<ThreadNode>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CommentNode {
    id: String,
    author: Option<Actor>,
    body: String,
    created_at: Timestamp,
    updated_at: Timestamp,
    url: Option<String>,
}

impl From<CommentNode> for Comment {
    fn from(node: CommentNode) -> Self {
        Self {
            id: node.id,
            author: node.author.map(Person::from),
            body: node.body,
            created_at: node.created_at,
            updated_at: node.updated_at,
            url: node.url,
            can_edit: false,
            reactions: Vec::new(),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum ReviewStateWire {
    Approved,
    ChangesRequested,
    Commented,
    Dismissed,
    Pending,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ReviewNode {
    id: String,
    author: Option<Actor>,
    state: ReviewStateWire,
    body: String,
    submitted_at: Option<Timestamp>,
}

impl From<ReviewStateWire> for ReviewState {
    fn from(state: ReviewStateWire) -> Self {
        match state {
            ReviewStateWire::Approved => Self::Approved,
            ReviewStateWire::ChangesRequested => Self::ChangesRequested,
            ReviewStateWire::Commented => Self::Commented,
            ReviewStateWire::Dismissed => Self::Dismissed,
            ReviewStateWire::Pending => Self::Pending,
        }
    }
}

impl From<ReviewNode> for Review {
    fn from(node: ReviewNode) -> Self {
        Self {
            id: node.id,
            author: node.author.map(Person::from),
            state: node.state.into(),
            body: node.body,
            submitted_at: node.submitted_at,
            reactions: Vec::new(),
        }
    }
}

/// A conversation comment as REST answers it. Its id is the node id, as
/// GraphQL reads name the same comment.
#[derive(Deserialize)]
pub(super) struct RestComment {
    node_id: String,
    user: Option<User>,
    body: Option<String>,
    created_at: Timestamp,
    updated_at: Timestamp,
    html_url: Option<String>,
}

impl From<RestComment> for Comment {
    fn from(comment: RestComment) -> Self {
        Self {
            id: comment.node_id,
            author: comment.user.map(Person::from),
            body: comment.body.unwrap_or_default(),
            created_at: comment.created_at,
            updated_at: comment.updated_at,
            url: comment.html_url,
            can_edit: false,
            reactions: Vec::new(),
        }
    }
}

#[derive(Deserialize)]
pub(super) struct RestReview {
    node_id: String,
    user: Option<User>,
    state: ReviewStateWire,
    body: Option<String>,
    submitted_at: Option<Timestamp>,
}

impl From<RestReview> for Review {
    fn from(review: RestReview) -> Self {
        Self {
            id: review.node_id,
            author: review.user.map(Person::from),
            state: review.state.into(),
            body: review.body.unwrap_or_default(),
            submitted_at: review.submitted_at,
            reactions: Vec::new(),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ReplyData {
    pub add_pull_request_review_thread_reply: ReplyPayload,
}

#[derive(Deserialize)]
pub(super) struct ReplyPayload {
    pub comment: Option<CommentNode>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(super) enum DiffSide {
    Left,
    Right,
}

impl From<Side> for DiffSide {
    fn from(side: Side) -> Self {
        match side {
            Side::Old => Self::Left,
            Side::New => Self::Right,
        }
    }
}

impl From<DiffSide> for Side {
    fn from(side: DiffSide) -> Self {
        match side {
            DiffSide::Left => Self::Old,
            DiffSide::Right => Self::New,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ThreadNode {
    pub id: String,
    pub path: String,
    pub line: Option<u64>,
    pub start_line: Option<u64>,
    pub diff_side: DiffSide,
    pub is_resolved: bool,
    pub is_outdated: bool,
    pub viewer_can_resolve: bool,
    pub viewer_can_unresolve: bool,
    pub viewer_can_reply: bool,
    pub comments: NodeList<CommentNode>,
}

#[derive(Deserialize)]
pub(super) struct Sha {
    pub sha: String,
}

#[derive(Deserialize)]
pub(super) struct Pull {
    pub node_id: String,
    pub head: Sha,
    pub base: Sha,
}

#[derive(Deserialize)]
pub(super) struct Comparison {
    pub merge_base_commit: Sha,
}

#[derive(Deserialize)]
pub(super) struct CheckRuns {
    pub total_count: u64,
    pub check_runs: Vec<CheckRun>,
}

#[derive(Deserialize)]
pub(super) struct CheckOutput {
    pub title: Option<String>,
    pub summary: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum RunStatus {
    Queued,
    InProgress,
    Completed,
    #[serde(other)]
    Waiting,
}

impl From<RunStatus> for CheckStatus {
    fn from(status: RunStatus) -> Self {
        match status {
            RunStatus::Queued | RunStatus::Waiting => Self::Queued,
            RunStatus::InProgress => Self::InProgress,
            RunStatus::Completed => Self::Completed,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum RunConclusion {
    Success,
    Failure,
    Neutral,
    Cancelled,
    Skipped,
    TimedOut,
    ActionRequired,
    #[serde(other)]
    Stale,
}

impl From<RunConclusion> for CheckConclusion {
    fn from(conclusion: RunConclusion) -> Self {
        match conclusion {
            RunConclusion::Success => Self::Success,
            RunConclusion::Failure => Self::Failure,
            RunConclusion::Neutral | RunConclusion::Stale => Self::Neutral,
            RunConclusion::Cancelled => Self::Cancelled,
            RunConclusion::Skipped => Self::Skipped,
            RunConclusion::TimedOut => Self::TimedOut,
            RunConclusion::ActionRequired => Self::ActionRequired,
        }
    }
}

#[derive(Deserialize)]
pub(super) struct CheckRun {
    pub name: String,
    pub status: RunStatus,
    pub conclusion: Option<RunConclusion>,
    pub html_url: Option<String>,
    pub details_url: Option<String>,
    pub started_at: Option<Timestamp>,
    pub completed_at: Option<Timestamp>,
    pub output: Option<CheckOutput>,
}

#[derive(Deserialize)]
pub(super) struct CombinedStatus {
    pub statuses: Vec<CommitStatus>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CommitState {
    Success,
    Failure,
    Error,
    #[serde(other)]
    Pending,
}

#[derive(Deserialize)]
pub(super) struct CommitStatus {
    pub context: String,
    pub state: CommitState,
    pub target_url: Option<String>,
    pub description: Option<String>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum FileChange {
    Added,
    Removed,
    Renamed,
    Copied,
    #[serde(other)]
    Modified,
}

impl From<FileChange> for FileStatus {
    fn from(change: FileChange) -> Self {
        match change {
            FileChange::Added => Self::Added,
            FileChange::Removed => Self::Removed,
            FileChange::Renamed => Self::Renamed,
            FileChange::Copied => Self::Copied,
            FileChange::Modified => Self::Modified,
        }
    }
}

#[derive(Deserialize)]
pub(super) struct PullFile {
    pub filename: String,
    pub previous_filename: Option<String>,
    pub status: FileChange,
    pub additions: u64,
    pub deletions: u64,
    pub changes: u64,
    pub patch: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct Label {
    pub name: String,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum IssueState {
    Open,
    Closed,
}

/// An issue as REST answers it. GitHub answers pull requests here too, each
/// with a `pull_request` object.
#[derive(Deserialize)]
pub(super) struct RestIssue {
    pub number: u64,
    pub title: String,
    pub html_url: String,
    pub state: IssueState,
    pub user: Option<User>,
    pub assignee: Option<User>,
    #[serde(default)]
    pub labels: Vec<Label>,
    pub body: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub repository_url: String,
    pub pull_request: Option<IgnoredAny>,
}

#[derive(Deserialize)]
pub(super) struct IssueSearch {
    pub total_count: u64,
    pub items: Vec<RestIssue>,
}

#[derive(Deserialize)]
pub(super) struct RepositoryPermissions {
    pub push: bool,
}

#[derive(Deserialize)]
pub(super) struct RestRepository {
    pub default_branch: String,
    /// Absent when GitHub does not say what the credential may do.
    pub permissions: Option<RepositoryPermissions>,
}

#[derive(Deserialize)]
pub(super) struct CreatedPull {
    pub number: u64,
}

/// A 422's body: a summary and the reasons under it, each an object with a
/// `message` or a bare string.
#[derive(Deserialize)]
pub(super) struct ValidationFailure {
    pub message: Option<String>,
    #[serde(default)]
    pub errors: Vec<Value>,
}

impl ValidationFailure {
    pub fn reasons(&self) -> impl Iterator<Item = &str> {
        self.errors.iter().filter_map(|error| {
            error
                .as_str()
                .or_else(|| error.get(MESSAGE_FIELD)?.as_str())
        })
    }
}
