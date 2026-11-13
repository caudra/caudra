//! Gitea's and Forgejo's answers as they send them, and how each becomes the
//! neutral model.

use jiff::Timestamp;
use serde::Deserialize;

use crate::model::{
    ChangeRequest, ChangeRequestState, ChecksSummary, CloneUrls, Comment, Label, Participant,
    Person, Reaction, ReactionGroup, RepoRef, RepositorySummary, ReviewState,
};

/// The title prefixes both products read as a work-in-progress pull request,
/// lowercase. The first is the one written.
const DRAFT_MARKERS: [&str; 2] = ["wip:", "[wip]"];
pub(super) const DRAFT_PREFIX: &str = "WIP: ";
const COLOR_MARK: char = '#';
const TEAM_SEPARATOR: char = '/';
const COLOR_DIGITS: usize = 6;
const CLOSED: &str = "closed";
pub(super) const APPROVED: &str = "APPROVED";
pub(super) const REQUEST_CHANGES: &str = "REQUEST_CHANGES";
pub(super) const COMMENT: &str = "COMMENT";
pub(super) const PENDING: &str = "PENDING";
pub(super) const REQUEST_REVIEW: &str = "REQUEST_REVIEW";
const SUCCESS: &str = "success";
const PENDING_STATUS: &str = "pending";
const FAILURE: &str = "failure";
const ERROR: &str = "error";
const WARNING: &str = "warning";
/// The users a reaction group names, for a tooltip.
const USERS_SHOWN: usize = 3;
/// The reactions in the order the picker offers them.
const REACTIONS: [Reaction; 8] = [
    Reaction::ThumbsUp,
    Reaction::ThumbsDown,
    Reaction::Laugh,
    Reaction::Hooray,
    Reaction::Confused,
    Reaction::Heart,
    Reaction::Rocket,
    Reaction::Eyes,
];

#[derive(Deserialize)]
pub(super) struct VersionReply {
    pub version: String,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct User {
    pub id: i64,
    pub login: String,
    #[serde(default)]
    pub full_name: String,
    #[serde(default)]
    pub html_url: String,
}

impl From<User> for Person {
    fn from(user: User) -> Self {
        Self {
            login: user.login,
            name: Some(user.full_name).filter(|name| !name.is_empty()),
            url: Some(user.html_url).filter(|url| !url.is_empty()),
        }
    }
}

impl From<User> for Participant {
    fn from(user: User) -> Self {
        let person = Person::from(user);
        Self {
            login: person.login,
            name: person.name,
            team: false,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub(super) struct Permissions {
    #[serde(default)]
    pub admin: bool,
    #[serde(default)]
    pub push: bool,
}

impl Permissions {
    pub fn writes(&self) -> bool {
        self.admin || self.push
    }
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct RepoReply {
    pub full_name: String,
    #[serde(default)]
    pub default_branch: String,
    pub permissions: Option<Permissions>,
    #[serde(default)]
    pub clone_url: String,
    #[serde(default)]
    pub ssh_url: String,
    #[serde(default)]
    pub allow_merge_commits: bool,
    #[serde(default)]
    pub allow_rebase: bool,
    #[serde(default)]
    pub allow_rebase_explicit: bool,
    #[serde(default)]
    pub allow_squash_merge: bool,
    pub default_merge_style: Option<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub private: bool,
    #[serde(default)]
    pub html_url: String,
    #[serde(default)]
    pub empty: bool,
    pub updated_at: Option<Timestamp>,
}

impl RepoReply {
    pub fn clone_urls(&self) -> CloneUrls {
        CloneUrls {
            https: self.clone_url.clone(),
            ssh: Some(self.ssh_url.clone()).filter(|url| !url.is_empty()),
        }
    }

    /// `None` when the server names it by a path that is no repository.
    pub fn summary(self) -> Option<RepositorySummary> {
        Some(RepositorySummary {
            path: RepoRef::parse(&self.full_name).ok()?,
            clone_urls: self.clone_urls(),
            description: Some(self.description).filter(|text| !text.is_empty()),
            private: self.private,
            url: self.html_url,
            default_branch: Some(self.default_branch)
                .filter(|branch| !self.empty && !branch.is_empty()),
            updated_at: self.updated_at,
        })
    }
}

/// What `/repos/search` answers.
#[derive(Debug, Deserialize)]
pub(super) struct RepoSearch {
    #[serde(default)]
    pub data: Vec<RepoReply>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct Branch {
    #[serde(rename = "ref")]
    pub name: String,
    pub sha: String,
    pub repo: Option<RepoReply>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct LabelReply {
    #[serde(default)]
    pub id: u64,
    pub name: String,
    #[serde(default)]
    pub color: String,
    #[serde(default)]
    pub description: String,
}

impl From<LabelReply> for Label {
    fn from(label: LabelReply) -> Self {
        let color = label.color.trim_start_matches(COLOR_MARK);
        Self {
            color: (color.len() == COLOR_DIGITS
                && color.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .then(|| color.to_ascii_lowercase()),
            description: Some(label.description).filter(|text| !text.is_empty()),
            name: label.name,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct Organization {
    pub name: String,
    #[serde(default)]
    pub full_name: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct OrganizationPermissions {
    #[serde(default)]
    pub can_create_repository: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct Team {
    pub name: String,
    pub organization: Option<Organization>,
}

/// A team as `org/team`, of `owner` where the server leaves its
/// organization out, as an organization's own team list does.
pub(super) fn team_participant(team: &Team, owner: &str) -> Participant {
    let organization = team
        .organization
        .as_ref()
        .map_or(owner, |organization| organization.name.as_str());
    Participant {
        login: format!("{organization}{TEAM_SEPARATOR}{}", team.name),
        name: None,
        team: true,
    }
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct PullRequest {
    pub number: u64,
    pub title: String,
    pub html_url: String,
    pub state: String,
    #[serde(default)]
    pub merged: bool,
    #[serde(default)]
    pub draft: bool,
    pub user: Option<User>,
    pub head: Branch,
    pub base: Branch,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    #[serde(default)]
    pub comments: u64,
    pub additions: Option<u64>,
    pub deletions: Option<u64>,
    pub changed_files: Option<u64>,
    #[serde(default)]
    pub labels: Vec<LabelReply>,
    pub body: Option<String>,
    #[serde(default)]
    pub mergeable: bool,
    pub merge_base: Option<String>,
    #[serde(default)]
    pub is_locked: bool,
    #[serde(default)]
    pub requested_reviewers: Option<Vec<User>>,
    #[serde(default)]
    pub requested_reviewers_teams: Option<Vec<Team>>,
}

impl PullRequest {
    pub fn open(&self) -> bool {
        self.state() == ChangeRequestState::Open
    }

    pub fn state(&self) -> ChangeRequestState {
        if self.merged {
            ChangeRequestState::Merged
        } else if self.state == CLOSED {
            ChangeRequestState::Closed
        } else {
            ChangeRequestState::Open
        }
    }

    pub fn is_draft(&self) -> bool {
        self.draft || is_drafted(&self.title)
    }

    pub fn same_repository(&self) -> bool {
        match (&self.head.repo, &self.base.repo) {
            (Some(head), Some(base)) => head.full_name.eq_ignore_ascii_case(&base.full_name),
            _ => false,
        }
    }

    pub fn summary(&self) -> ChangeRequest {
        ChangeRequest {
            number: self.number,
            title: self.title.clone(),
            url: self.html_url.clone(),
            state: self.state(),
            draft: self.is_draft(),
            author: self.user.clone().map(Into::into),
            head_ref: self.head.name.clone(),
            head_sha: self.head.sha.clone(),
            base_ref: self.base.name.clone(),
            created_at: self.created_at,
            updated_at: self.updated_at,
            comments: self.comments,
            checks: None,
            review_decision: None,
            additions: self.additions,
            deletions: self.deletions,
            changed_files: self.changed_files,
            labels: self.labels.iter().cloned().map(Into::into).collect(),
        }
    }
}

/// Whether `title` starts with a work-in-progress prefix.
pub(super) fn is_drafted(title: &str) -> bool {
    undrafted(title).len() != title.trim_start().len()
}

pub(super) fn undrafted(title: &str) -> &str {
    let mut rest = title.trim_start();
    while let Some(marker) = DRAFT_MARKERS.iter().find(|marker| {
        rest.get(..marker.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(marker))
    }) {
        rest = rest[marker.len()..].trim_start();
    }
    rest
}

pub(super) fn drafted(title: &str) -> String {
    format!("{DRAFT_PREFIX}{}", undrafted(title))
}

/// A conversation comment on an issue or pull request.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct IssueComment {
    pub id: u64,
    pub user: Option<User>,
    #[serde(default)]
    pub body: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    #[serde(default)]
    pub html_url: String,
    /// The web page of the issue it is on, empty on a pull request.
    #[serde(default)]
    pub issue_url: String,
    /// The web page of the pull request it is on, empty on an issue.
    #[serde(default)]
    pub pull_request_url: String,
}

impl IssueComment {
    pub fn into_comment(self, viewer: Option<&User>) -> Comment {
        comment(
            self.id,
            self.user,
            self.body,
            self.created_at,
            self.updated_at,
            self.html_url,
            viewer,
        )
    }
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct PullReview {
    pub id: u64,
    pub user: Option<User>,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub commit_id: String,
    #[serde(default)]
    pub dismissed: bool,
    #[serde(default)]
    pub comments_count: u64,
    pub submitted_at: Option<Timestamp>,
}

impl PullReview {
    /// Whether it is a review someone gave, rather than a request for one
    /// or a draft only its author sees.
    pub fn published(&self) -> bool {
        self.state != PENDING && self.state != REQUEST_REVIEW
    }

    pub fn review_state(&self) -> ReviewState {
        if self.dismissed {
            return ReviewState::Dismissed;
        }
        match self.state.as_str() {
            APPROVED => ReviewState::Approved,
            REQUEST_CHANGES => ReviewState::ChangesRequested,
            PENDING => ReviewState::Pending,
            _ => ReviewState::Commented,
        }
    }
}

/// A line comment of a review. `position` is a line of the new side and
/// `original_position` one of the old, whichever is not zero. Forgejo's
/// `extra_lines_count` extends it over the lines below.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct ReviewComment {
    pub id: u64,
    pub user: Option<User>,
    #[serde(default)]
    pub body: String,
    pub path: String,
    #[serde(default)]
    pub position: u64,
    #[serde(default)]
    pub original_position: u64,
    #[serde(default)]
    pub extra_lines_count: u64,
    pub resolver: Option<User>,
    #[serde(default)]
    pub html_url: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl ReviewComment {
    pub fn into_comment(self, viewer: Option<&User>) -> Comment {
        comment(
            self.id,
            self.user,
            self.body,
            self.created_at,
            self.updated_at,
            self.html_url,
            viewer,
        )
    }
}

fn comment(
    id: u64,
    user: Option<User>,
    body: String,
    created_at: Timestamp,
    updated_at: Timestamp,
    url: String,
    viewer: Option<&User>,
) -> Comment {
    Comment {
        id: id.to_string(),
        can_edit: viewer
            .is_some_and(|viewer| user.as_ref().is_some_and(|user| user.id == viewer.id)),
        author: user.map(Into::into),
        body,
        created_at,
        updated_at,
        url: Some(url).filter(|url| !url.is_empty()),
        reactions: Vec::new(),
    }
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct CombinedStatus {
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub statuses: Option<Vec<CommitStatus>>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct CommitStatus {
    #[serde(default)]
    pub context: String,
    #[serde(default)]
    pub status: String,
    pub description: Option<String>,
    pub target_url: Option<String>,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
}

/// The summary a combined commit status stands for.
pub(super) fn checks_summary(state: &str) -> Option<ChecksSummary> {
    match state {
        SUCCESS => Some(ChecksSummary::Success),
        PENDING_STATUS => Some(ChecksSummary::Pending),
        FAILURE | ERROR => Some(ChecksSummary::Failure),
        WARNING => Some(ChecksSummary::Neutral),
        _ => None,
    }
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct WorkflowRuns {
    #[serde(default)]
    pub workflow_runs: Vec<WorkflowRun>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct WorkflowRun {
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub head_sha: String,
    #[serde(default)]
    pub display_title: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub status: String,
    pub html_url: Option<String>,
    pub created_at: Option<Timestamp>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct ChangedFileReply {
    pub filename: String,
    pub previous_filename: Option<String>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub additions: u64,
    #[serde(default)]
    pub deletions: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct Compare {
    #[serde(default)]
    pub total_commits: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct RepositoryName {
    pub full_name: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct Issue {
    pub number: u64,
    pub title: String,
    pub html_url: String,
    pub state: String,
    pub user: Option<User>,
    pub assignee: Option<User>,
    #[serde(default)]
    pub assignees: Option<Vec<User>>,
    #[serde(default)]
    pub labels: Vec<LabelReply>,
    pub body: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub repository: Option<RepositoryName>,
    /// Set on a pull request, which the issues routes list too.
    pub pull_request: Option<PullMarker>,
}

#[derive(Debug, Deserialize)]
pub(super) struct PullMarker {
    #[serde(default)]
    pub merged: bool,
    #[serde(default)]
    pub draft: bool,
}

impl Issue {
    pub fn done(&self) -> bool {
        self.state == CLOSED
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct ReactionReply {
    pub user: Option<User>,
    pub content: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct UiSettings {
    #[serde(default)]
    pub allowed_reactions: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct BranchReply {
    pub commit: BranchCommit,
}

#[derive(Debug, Deserialize)]
pub(super) struct BranchCommit {
    pub id: String,
}

/// One event of an issue's timeline, of which only a few kinds matter here.
#[derive(Debug, Deserialize)]
pub(super) struct TimelineEvent {
    #[serde(rename = "type", default)]
    pub kind: String,
    pub user: Option<User>,
}

/// A reaction as both products name it.
pub(super) fn reaction_name(reaction: Reaction) -> &'static str {
    match reaction {
        Reaction::ThumbsUp => "+1",
        Reaction::ThumbsDown => "-1",
        Reaction::Laugh => "laugh",
        Reaction::Hooray => "hooray",
        Reaction::Confused => "confused",
        Reaction::Heart => "heart",
        Reaction::Rocket => "rocket",
        Reaction::Eyes => "eyes",
    }
}

/// Reactions grouped in the order the picker offers them. One the picker
/// has no button for is left out.
pub(super) fn reaction_groups(reactions: &[ReactionReply], viewer: &User) -> Vec<ReactionGroup> {
    REACTIONS
        .into_iter()
        .filter_map(|reaction| {
            let name = reaction_name(reaction);
            let users: Vec<&User> = reactions
                .iter()
                .filter(|given| given.content == name)
                .filter_map(|given| given.user.as_ref())
                .collect();
            (!users.is_empty()).then(|| ReactionGroup {
                reaction,
                count: users.len() as u64,
                viewer_reacted: users.iter().any(|user| user.id == viewer.id),
                users: users
                    .iter()
                    .take(USERS_SHOWN)
                    .map(|user| user.login.clone())
                    .collect(),
            })
        })
        .collect()
}
