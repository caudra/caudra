//! GitHub's answers as it sends them, and how each becomes the neutral model.

use jiff::Timestamp;
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::IntegrationError;
use crate::model::{
    AutoMerge, ChangeRequest, ChangeRequestState, CheckConclusion, CheckStatus, ChecksSummary,
    CloneUrls, Comment, FileStatus, Label, MergeMethod, Mergeable, Participant, Person, Reaction,
    ReactionGroup, RepoRef, RepositorySummary, Review, ReviewDecision, ReviewState, SearchEntry,
    Side, ViewedState,
};

const MESSAGE_FIELD: &str = "message";
const GIT_SUFFIX: &str = ".git";
pub(super) const ACTION_REQUIRED: &str = "action_required";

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

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(super) enum PullState {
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
    pub total_count: u64,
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
    labels: Option<NodeList<LabelNode>>,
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
            labels: summary
                .labels
                .map(|labels| labels.nodes.into_iter().map(Label::from).collect())
                .unwrap_or_default(),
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
    pub viewer_can_update_branch: bool,
    pub viewer_did_author: bool,
    pub head_repository: Option<HeadRepository>,
    #[serde(default)]
    pub is_cross_repository: bool,
    #[serde(default)]
    pub is_merge_queue_enabled: bool,
    pub auto_merge_request: Option<AutoMergeRequest>,
    pub base_ref: Option<BaseRef>,
    pub reaction_groups: Option<Vec<ReactionGroupNode>>,
    pub review_requests: Option<NodeList<ReviewRequest>>,
    pub conversation: Nodes<CommentNode>,
    pub reviews: Nodes<ReviewNode>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct HeadRepository {
    pub viewer_permission: Option<Permission>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AutoMergeRequest {
    pub merge_method: MergeMethodWire,
    pub enabled_by: Option<Actor>,
}

impl From<AutoMergeRequest> for AutoMerge {
    fn from(request: AutoMergeRequest) -> Self {
        Self {
            method: request.merge_method.into(),
            enabled_by: request.enabled_by.map(Person::from),
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(super) enum MergeMethodWire {
    Merge,
    Squash,
    Rebase,
}

impl From<MergeMethodWire> for MergeMethod {
    fn from(method: MergeMethodWire) -> Self {
        match method {
            MergeMethodWire::Merge => Self::Merge,
            MergeMethodWire::Squash => Self::Squash,
            MergeMethodWire::Rebase => Self::Rebase,
        }
    }
}

impl From<MergeMethod> for MergeMethodWire {
    fn from(method: MergeMethod) -> Self {
        match method {
            MergeMethod::Merge => Self::Merge,
            MergeMethod::Squash => Self::Squash,
            MergeMethod::Rebase => Self::Rebase,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct BaseRef {
    pub compare: Option<BehindBy>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct BehindBy {
    pub behind_by: u64,
}

impl BaseRef {
    pub fn behind_by(this: Option<Self>) -> Option<u64> {
        Some(this?.compare?.behind_by)
    }
}

/// The repository fields a detail reads beside its pull request. A server
/// too old to name them leaves them out.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct MergeSettings {
    pub auto_merge_allowed: Option<bool>,
    merge_commit_allowed: Option<bool>,
    squash_merge_allowed: Option<bool>,
    rebase_merge_allowed: Option<bool>,
}

impl MergeSettings {
    /// The methods the repository allows, or `None` when it names none.
    pub fn methods(&self) -> Option<Vec<MergeMethod>> {
        let allowed = [
            (self.merge_commit_allowed, MergeMethod::Merge),
            (self.squash_merge_allowed, MergeMethod::Squash),
            (self.rebase_merge_allowed, MergeMethod::Rebase),
        ];
        allowed
            .iter()
            .any(|(allowed, _)| allowed.is_some())
            .then(|| {
                allowed
                    .into_iter()
                    .filter_map(|(allowed, method)| (allowed == Some(true)).then_some(method))
                    .collect()
            })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct BranchState {
    pub id: String,
    pub state: PullState,
    pub head_ref_name: String,
    pub head_ref_oid: String,
    pub base_ref_name: String,
    pub is_cross_repository: bool,
    pub head_ref: Option<HeadRef>,
    pub head_repository: Option<BranchRepository>,
    pub base_ref: Option<BaseRef>,
}

#[derive(Deserialize)]
pub(super) struct HeadRef {
    pub target: Option<Oid>,
}

#[derive(Deserialize)]
pub(super) struct Oid {
    pub oid: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct BranchRepository {
    pub id: String,
    pub default_branch_ref: Option<DefaultBranch>,
}

#[derive(Deserialize)]
pub(super) struct DefaultBranch {
    pub name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Reverted {
    pub revert_pull_request: RevertPayload,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RevertPayload {
    pub revert_pull_request: Option<Summary>,
}

#[derive(Deserialize)]
pub(super) struct WorkflowRuns {
    pub workflow_runs: Vec<WorkflowRun>,
}

#[derive(Deserialize)]
pub(super) struct WorkflowRun {
    pub id: u64,
    pub name: Option<String>,
    pub head_branch: Option<String>,
    pub head_sha: String,
    pub status: Option<String>,
    pub conclusion: Option<String>,
    pub html_url: Option<String>,
    pub created_at: Option<Timestamp>,
}

impl WorkflowRun {
    /// Waiting for someone with write access to let it run.
    pub fn awaits_approval(&self) -> bool {
        [&self.status, &self.conclusion]
            .into_iter()
            .any(|value| value.as_deref() == Some(ACTION_REQUIRED))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ReviewRequest {
    pub requested_reviewer: Option<RequestedReviewer>,
}

/// A user, or a team when `combined_slug` is set. Any other kind of reviewer
/// answers neither.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RequestedReviewer {
    login: Option<String>,
    combined_slug: Option<String>,
    name: Option<String>,
}

impl RequestedReviewer {
    pub fn participant(self) -> Option<Participant> {
        let name = self.name.filter(|name| !name.is_empty());
        match (self.combined_slug, self.login) {
            (Some(slug), _) => Some(Participant {
                login: slug,
                name,
                team: true,
            }),
            (None, Some(login)) => Some(Participant {
                login,
                name,
                team: false,
            }),
            (None, None) => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(super) enum ReactionContent {
    ThumbsUp,
    ThumbsDown,
    Laugh,
    Hooray,
    Confused,
    Heart,
    Rocket,
    Eyes,
    #[serde(other)]
    Unknown,
}

impl From<Reaction> for ReactionContent {
    fn from(reaction: Reaction) -> Self {
        match reaction {
            Reaction::ThumbsUp => Self::ThumbsUp,
            Reaction::ThumbsDown => Self::ThumbsDown,
            Reaction::Laugh => Self::Laugh,
            Reaction::Hooray => Self::Hooray,
            Reaction::Confused => Self::Confused,
            Reaction::Heart => Self::Heart,
            Reaction::Rocket => Self::Rocket,
            Reaction::Eyes => Self::Eyes,
        }
    }
}

impl ReactionContent {
    fn reaction(self) -> Option<Reaction> {
        Some(match self {
            Self::ThumbsUp => Reaction::ThumbsUp,
            Self::ThumbsDown => Reaction::ThumbsDown,
            Self::Laugh => Reaction::Laugh,
            Self::Hooray => Reaction::Hooray,
            Self::Confused => Reaction::Confused,
            Self::Heart => Reaction::Heart,
            Self::Rocket => Reaction::Rocket,
            Self::Eyes => Reaction::Eyes,
            Self::Unknown => return None,
        })
    }
}

#[derive(Deserialize)]
pub(super) struct Reactor {
    login: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Reactors {
    total_count: u64,
    nodes: Vec<Reactor>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ReactionGroupNode {
    content: ReactionContent,
    viewer_has_reacted: bool,
    reactors: Reactors,
}

/// The reactions someone gave, leaving out those nobody did and those this
/// code does not know.
pub(super) fn reactions(groups: Option<Vec<ReactionGroupNode>>) -> Vec<ReactionGroup> {
    groups
        .unwrap_or_default()
        .into_iter()
        .filter(|group| group.reactors.total_count > 0)
        .filter_map(|group| {
            Some(ReactionGroup {
                reaction: group.content.reaction()?,
                count: group.reactors.total_count,
                viewer_reacted: group.viewer_has_reacted,
                users: group
                    .reactors
                    .nodes
                    .into_iter()
                    .filter_map(|reactor| reactor.login)
                    .collect(),
            })
        })
        .collect()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DetailRepository {
    pub viewer_permission: Option<Permission>,
    #[serde(flatten)]
    pub merge: MergeSettings,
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
    viewer_did_author: bool,
    viewer_can_update: bool,
    viewer_can_delete: bool,
    reaction_groups: Option<Vec<ReactionGroupNode>>,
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
            can_edit: node.viewer_did_author && node.viewer_can_update && node.viewer_can_delete,
            reactions: reactions(node.reaction_groups),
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
    reaction_groups: Option<Vec<ReactionGroupNode>>,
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
            reactions: reactions(node.reaction_groups),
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
    pub head: PullEnd,
    pub base: PullEnd,
}

impl Pull {
    /// Whether the head lives in another repository, such as a fork. A head
    /// whose repository is gone, or that GitHub does not name, counts as not.
    pub fn cross_repository(&self) -> bool {
        match (&self.head.repo, &self.base.repo) {
            (Some(head), Some(base)) => !head.full_name.eq_ignore_ascii_case(&base.full_name),
            _ => false,
        }
    }

    pub fn head_owner(&self) -> Option<&str> {
        self.head
            .repo
            .as_ref()
            .map(|repo| repo.owner.login.as_str())
    }
}

/// The head or base of a pull request as REST answers it.
#[derive(Deserialize)]
pub(super) struct PullEnd {
    pub sha: String,
    #[serde(rename = "ref")]
    pub branch: Option<String>,
    pub repo: Option<PullRepository>,
}

#[derive(Deserialize)]
pub(super) struct PullRepository {
    pub full_name: String,
    pub owner: Owner,
}

#[derive(Deserialize)]
pub(super) struct Owner {
    pub login: String,
}

#[derive(Deserialize)]
pub(super) struct Comparison {
    pub merge_base_commit: Sha,
}

/// Each side is left out when it was not asked for.
#[derive(Default, Deserialize)]
pub(super) struct BlobSizes {
    pub old: Option<BlobSize>,
    pub new: Option<BlobSize>,
}

/// `byteSize` is left out when the object is not a blob.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct BlobSize {
    pub byte_size: Option<u64>,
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
    /// The file's blob at the head.
    pub sha: Option<String>,
}

/// A label as both REST and GraphQL answer it.
#[derive(Deserialize)]
pub(super) struct LabelNode {
    pub name: String,
    color: Option<String>,
    description: Option<String>,
}

impl From<LabelNode> for Label {
    fn from(label: LabelNode) -> Self {
        Self {
            name: label.name,
            color: label.color.filter(|color| !color.is_empty()),
            description: label
                .description
                .filter(|description| !description.is_empty()),
        }
    }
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
    pub labels: Vec<LabelNode>,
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
    pub clone_url: Option<String>,
    pub ssh_url: Option<String>,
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

/// The pull request a comment or review belongs to.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SubjectPull {
    pub number: u64,
    pub repository: SubjectRepository,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SubjectRepository {
    pub name_with_owner: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CommentSubject {
    pub viewer_did_author: bool,
    pub viewer_can_update: bool,
    pub viewer_can_delete: bool,
    pub pull_request: Option<SubjectPull>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ReviewSubject {
    pub pull_request: Option<SubjectPull>,
}

/// What a node id names, among the things a pull request holds.
#[derive(Deserialize)]
#[serde(tag = "__typename")]
pub(super) enum Subject {
    IssueComment(CommentSubject),
    PullRequestReviewComment(CommentSubject),
    PullRequestReview(ReviewSubject),
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
pub(super) struct SubjectData {
    pub node: Option<Subject>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct EditedIssueComment {
    pub update_issue_comment: EditedIssueCommentPayload,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct EditedIssueCommentPayload {
    pub issue_comment: Option<CommentNode>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct EditedReviewComment {
    pub update_pull_request_review_comment: EditedReviewCommentPayload,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct EditedReviewCommentPayload {
    pub pull_request_review_comment: Option<CommentNode>,
}

#[derive(Deserialize)]
pub(super) struct AssignableUser {
    pub login: String,
    pub name: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct Login {
    pub login: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CandidatePull {
    pub author: Option<Login>,
    pub review_requests: Option<NodeList<ReviewRequest>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CandidateRepository {
    pub assignable_users: NodeList<AssignableUser>,
    pub pull_request: Option<CandidatePull>,
}

#[derive(Deserialize)]
pub(super) struct RepositoryLabels {
    pub labels: Option<Nodes<LabelNode>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(super) enum FileViewedState {
    Viewed,
    Dismissed,
    #[serde(other)]
    Unviewed,
}

impl From<FileViewedState> for ViewedState {
    fn from(state: FileViewedState) -> Self {
        match state {
            FileViewedState::Viewed => Self::Viewed,
            FileViewedState::Dismissed => Self::Dismissed,
            FileViewedState::Unviewed => Self::Unviewed,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ViewedFileNode {
    pub path: String,
    pub viewer_viewed_state: FileViewedState,
}

#[derive(Deserialize)]
pub(super) struct PullFiles {
    pub files: Option<Nodes<ViewedFileNode>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub(super) enum Mergeability {
    Mergeable,
    Conflicting,
    #[serde(other)]
    Unknown,
}

/// A pull request as a search across repositories lists it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SearchRow {
    #[serde(flatten)]
    summary: Summary,
    repository: SubjectRepository,
    mergeable: Option<Mergeability>,
    merge_state_status: Option<MergeState>,
    review_requests: Option<NodeList<ReviewRequest>>,
}

impl SearchRow {
    /// `None` for a repository path GitHub names that is not one.
    pub fn entry(self, viewer: &str) -> Option<SearchEntry> {
        let review_requested = self
            .review_requests
            .map(|requests| requests.nodes)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|request| request.requested_reviewer?.participant())
            .any(|participant| !participant.team && participant.login.eq_ignore_ascii_case(viewer));
        let mergeable = match (self.mergeable, self.merge_state_status) {
            (Some(Mergeability::Conflicting), _) => Some(Mergeable::Conflicted),
            (Some(Mergeability::Mergeable), Some(state)) => Some(state.into()),
            (Some(Mergeability::Mergeable), None) => Some(Mergeable::Clean),
            (Some(Mergeability::Unknown), _) => Some(Mergeable::Unknown),
            (None, _) => None,
        };
        Some(SearchEntry {
            repo: RepoRef::parse(&self.repository.name_with_owner).ok()?,
            change: self.summary.into(),
            review_requested,
            mergeable,
        })
    }
}

#[derive(Deserialize)]
#[serde(tag = "__typename")]
pub(super) enum SearchNode {
    PullRequest(Box<SearchRow>),
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
pub(super) struct SearchData {
    pub viewer: Login,
    pub search: Nodes<SearchNode>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RepositoryPulls {
    pub pull_requests: NodeList<SearchRow>,
}

#[derive(Deserialize)]
pub(super) struct RepositoryPullsData {
    pub viewer: Login,
    pub repository: Option<RepositoryPulls>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct IssueCount {
    pub issue_count: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct CoveredRepository {
    pub pull_requests: Count,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PullStats {
    pub additions: Option<u64>,
    pub deletions: Option<u64>,
    pub changed_files: Option<u64>,
}

#[derive(Deserialize)]
pub(super) struct BranchName {
    pub name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RepositoryNode {
    name_with_owner: String,
    description: Option<String>,
    is_private: bool,
    url: String,
    ssh_url: Option<String>,
    default_branch_ref: Option<BranchName>,
    updated_at: Option<Timestamp>,
}

impl RepositoryNode {
    pub fn summary(self) -> Option<RepositorySummary> {
        Some(RepositorySummary {
            path: RepoRef::parse(&self.name_with_owner).ok()?,
            description: self
                .description
                .filter(|description| !description.is_empty()),
            private: self.is_private,
            clone_urls: CloneUrls {
                https: format!("{}{GIT_SUFFIX}", self.url),
                ssh: self.ssh_url,
            },
            url: self.url,
            default_branch: self.default_branch_ref.map(|branch| branch.name),
            updated_at: self.updated_at,
        })
    }
}

#[derive(Deserialize)]
#[serde(tag = "__typename")]
pub(super) enum RepositorySearchNode {
    Repository(Box<RepositoryNode>),
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
pub(super) struct RepositorySearchData {
    pub search: Nodes<RepositorySearchNode>,
}

#[derive(Deserialize)]
pub(super) struct ViewerRepositories {
    pub repositories: Nodes<RepositoryNode>,
}

#[derive(Deserialize)]
pub(super) struct ViewerData<T> {
    pub viewer: T,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Organization {
    pub login: String,
    pub name: Option<String>,
    pub viewer_can_create_repositories: bool,
}

#[derive(Deserialize)]
pub(super) struct OwnersViewer {
    pub login: String,
    pub name: Option<String>,
    pub organizations: NodeList<Organization>,
}

/// A repository as REST answers creating it.
#[derive(Deserialize)]
pub(super) struct CreatedRepository {
    full_name: String,
    description: Option<String>,
    private: bool,
    html_url: String,
    clone_url: String,
    ssh_url: Option<String>,
    updated_at: Option<Timestamp>,
}

impl CreatedRepository {
    /// Just created and empty, so without a default branch yet.
    pub fn summary(self) -> Result<RepositorySummary, IntegrationError> {
        Ok(RepositorySummary {
            path: RepoRef::parse(&self.full_name)?,
            description: self
                .description
                .filter(|description| !description.is_empty()),
            private: self.private,
            url: self.html_url,
            clone_urls: CloneUrls {
                https: self.clone_url,
                ssh: self.ssh_url,
            },
            default_branch: None,
            updated_at: self.updated_at,
        })
    }
}
