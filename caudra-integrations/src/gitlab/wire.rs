//! GitLab's answers as it sends them, and how each becomes the neutral model.

use jiff::Timestamp;
use serde::Deserialize;

use crate::model::{
    ChangeRequest, ChangeRequestState, ChecksSummary, Label, Mergeable, Participant, Person,
    Reaction, ReferenceState,
};

const DRAFT_MARKERS: [&str; 3] = ["[draft]", "(draft)", "draft:"];
pub(super) const DRAFT_PREFIX: &str = "Draft: ";
const COLOR_MARK: char = '#';
const COLOR_DIGITS: usize = 6;
/// Role levels as GitLab numbers them.
pub(super) const REPORTER: u32 = 20;
pub(super) const DEVELOPER: u32 = 30;
const REACTION_NAMES: [(Reaction, &str); 8] = [
    (Reaction::ThumbsUp, "thumbsup"),
    (Reaction::ThumbsDown, "thumbsdown"),
    (Reaction::Laugh, "laughing"),
    (Reaction::Hooray, "tada"),
    (Reaction::Confused, "confused"),
    (Reaction::Heart, "heart"),
    (Reaction::Rocket, "rocket"),
    (Reaction::Eyes, "eyes"),
];

#[derive(Deserialize)]
pub(super) struct GraphQlReply<T> {
    pub data: Option<T>,
    #[serde(default)]
    pub errors: Vec<GraphQlError>,
}

#[derive(Deserialize)]
pub(super) struct GraphQlError {
    pub message: String,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct User {
    pub id: u64,
    pub username: String,
    pub name: Option<String>,
    web_url: Option<String>,
}

impl From<User> for Person {
    fn from(user: User) -> Self {
        Self {
            login: user.username,
            name: user.name.filter(|name| !name.is_empty()),
            url: user.web_url,
        }
    }
}

impl From<User> for Participant {
    fn from(user: User) -> Self {
        Self {
            login: user.username,
            name: user.name.filter(|name| !name.is_empty()),
            team: false,
        }
    }
}

#[derive(Deserialize)]
pub(super) struct Access {
    access_level: u32,
}

#[derive(Deserialize)]
pub(super) struct ProjectPermissions {
    project_access: Option<Access>,
    group_access: Option<Access>,
}

#[derive(Deserialize)]
pub(super) struct Project {
    pub path_with_namespace: String,
    pub default_branch: Option<String>,
    pub web_url: String,
    pub http_url_to_repo: String,
    pub ssh_url_to_repo: Option<String>,
    pub description: Option<String>,
    pub visibility: Option<String>,
    pub last_activity_at: Option<Timestamp>,
    #[serde(default)]
    pub empty_repo: bool,
    pub merge_method: Option<String>,
    pub squash_option: Option<String>,
    pub permissions: Option<ProjectPermissions>,
}

impl Project {
    /// The higher of the account's roles on the project and its group.
    pub fn access_level(&self) -> u32 {
        self.permissions.as_ref().map_or(0, |permissions| {
            [&permissions.project_access, &permissions.group_access]
                .into_iter()
                .flatten()
                .map(|access| access.access_level)
                .max()
                .unwrap_or(0)
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum MergeRequestState {
    Opened,
    Closed,
    Merged,
    /// Briefly, while GitLab merges it.
    Locked,
}

impl From<MergeRequestState> for ChangeRequestState {
    fn from(state: MergeRequestState) -> Self {
        match state {
            MergeRequestState::Opened | MergeRequestState::Locked => Self::Open,
            MergeRequestState::Closed => Self::Closed,
            MergeRequestState::Merged => Self::Merged,
        }
    }
}

impl From<MergeRequestState> for ReferenceState {
    fn from(state: MergeRequestState) -> Self {
        match ChangeRequestState::from(state) {
            ChangeRequestState::Open => Self::Open,
            ChangeRequestState::Closed => Self::Closed,
            ChangeRequestState::Merged => Self::Merged,
        }
    }
}

/// A label as a name, or with its details when they were asked for.
#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum LabelWire {
    Name(String),
    Detailed {
        name: String,
        color: Option<String>,
        description: Option<String>,
    },
}

impl From<LabelWire> for Label {
    fn from(label: LabelWire) -> Self {
        match label {
            LabelWire::Name(name) => Self {
                name,
                color: None,
                description: None,
            },
            LabelWire::Detailed {
                name,
                color,
                description,
            } => Self {
                name,
                color: color.as_deref().and_then(hex_color),
                description: description.filter(|description| !description.is_empty()),
            },
        }
    }
}

/// `#D73A4A` as `d73a4a`. A colour that is not six hex digits is none.
pub(super) fn hex_color(color: &str) -> Option<String> {
    let digits = color.strip_prefix(COLOR_MARK)?;
    (digits.len() == COLOR_DIGITS && digits.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| digits.to_ascii_lowercase())
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct DiffRefs {
    pub base_sha: String,
    pub start_sha: String,
    pub head_sha: String,
}

#[derive(Deserialize)]
pub(super) struct Pipeline {
    pub sha: Option<String>,
    pub status: String,
    pub web_url: Option<String>,
    pub created_at: Option<Timestamp>,
    pub started_at: Option<Timestamp>,
    pub finished_at: Option<Timestamp>,
}

impl Pipeline {
    pub fn summary(&self) -> Option<ChecksSummary> {
        match self.status.as_str() {
            "success" => Some(ChecksSummary::Success),
            "failed" => Some(ChecksSummary::Failure),
            "canceled" | "skipped" | "manual" => Some(ChecksSummary::Neutral),
            "created"
            | "waiting_for_resource"
            | "preparing"
            | "pending"
            | "running"
            | "scheduled"
            | "waiting_for_callback" => Some(ChecksSummary::Pending),
            _ => None,
        }
    }
}

#[derive(Deserialize)]
pub(super) struct CanMerge {
    pub can_merge: bool,
}

#[derive(Deserialize)]
pub(super) struct MergeRequest {
    pub iid: u64,
    pub title: String,
    pub web_url: String,
    pub state: MergeRequestState,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub work_in_progress: bool,
    pub author: Option<User>,
    pub source_branch: String,
    pub sha: Option<String>,
    pub target_branch: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    #[serde(default)]
    pub user_notes_count: u64,
    #[serde(default)]
    pub labels: Vec<LabelWire>,
    #[serde(default)]
    pub reviewers: Vec<User>,
    pub source_project_id: u64,
    pub target_project_id: u64,
    pub description: Option<String>,
    pub detailed_merge_status: Option<String>,
    pub merge_status: Option<String>,
    #[serde(default)]
    pub has_conflicts: bool,
    pub diverged_commits_count: Option<u64>,
    pub user: Option<CanMerge>,
    #[serde(default)]
    pub merge_when_pipeline_succeeds: bool,
    pub merge_user: Option<User>,
    #[serde(default)]
    pub squash: bool,
    pub diff_refs: Option<DiffRefs>,
    pub head_pipeline: Option<Pipeline>,
    pub discussion_locked: Option<bool>,
    pub changes_count: Option<String>,
}

impl MergeRequest {
    pub fn is_draft(&self) -> bool {
        self.draft || self.work_in_progress
    }

    pub fn head_sha(&self) -> &str {
        self.diff_refs
            .as_ref()
            .map(|refs| refs.head_sha.as_str())
            .or(self.sha.as_deref())
            .unwrap_or_default()
    }

    pub fn locked(&self) -> bool {
        self.discussion_locked.unwrap_or(false)
    }

    /// What a listing says about merging, `None` when it says nothing.
    pub fn listed_mergeable(&self) -> Option<Mergeable> {
        if self.has_conflicts {
            return Some(Mergeable::Conflicted);
        }
        (self.detailed_merge_status.is_some() || self.merge_status.is_some())
            .then(|| self.mergeable())
    }

    pub fn mergeable(&self) -> Mergeable {
        match self.detailed_merge_status.as_deref() {
            Some("mergeable") => Mergeable::Clean,
            Some("conflict") => Mergeable::Conflicted,
            Some("need_rebase") => Mergeable::Behind,
            Some("checking" | "unchecked" | "preparing" | "approvals_syncing") => {
                Mergeable::Unknown
            }
            Some(_) => Mergeable::Blocked,
            None => match self.merge_status.as_deref() {
                Some("can_be_merged") => Mergeable::Clean,
                Some("cannot_be_merged") if self.has_conflicts => Mergeable::Conflicted,
                Some("cannot_be_merged") => Mergeable::Blocked,
                _ => Mergeable::Unknown,
            },
        }
    }

    /// The change request as every list shows it. The title leaves out the
    /// draft marker, which `draft` already says.
    pub fn summary(self) -> ChangeRequest {
        let draft = self.is_draft();
        ChangeRequest {
            number: self.iid,
            title: undrafted(&self.title).to_owned(),
            url: self.web_url,
            state: self.state.into(),
            draft,
            author: self.author.map(Person::from),
            head_ref: self.source_branch,
            head_sha: self
                .diff_refs
                .map(|refs| refs.head_sha)
                .or(self.sha)
                .unwrap_or_default(),
            base_ref: self.target_branch,
            created_at: self.created_at,
            updated_at: self.updated_at,
            comments: self.user_notes_count,
            checks: self.head_pipeline.as_ref().and_then(Pipeline::summary),
            review_decision: None,
            additions: None,
            deletions: None,
            changed_files: self
                .changes_count
                .as_deref()
                .and_then(|count| count.parse().ok()),
            labels: self.labels.into_iter().map(Label::from).collect(),
        }
    }
}

/// `title` without the markers that make a merge request a draft.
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

#[derive(Debug, Clone, Deserialize)]
pub(super) struct LinePoint {
    pub old_line: Option<u64>,
    pub new_line: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct LineRange {
    pub start: LinePoint,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct Position {
    pub base_sha: Option<String>,
    pub start_sha: Option<String>,
    pub head_sha: Option<String>,
    pub old_path: Option<String>,
    pub new_path: Option<String>,
    pub position_type: Option<String>,
    pub old_line: Option<u64>,
    pub new_line: Option<u64>,
    pub line_range: Option<LineRange>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct Note {
    pub id: u64,
    pub body: String,
    pub author: Option<User>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    #[serde(default)]
    pub system: bool,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    #[serde(default)]
    pub resolvable: bool,
    #[serde(default)]
    pub resolved: bool,
    pub position: Option<Position>,
}

#[derive(Deserialize)]
pub(super) struct Discussion {
    pub id: String,
    pub notes: Vec<Note>,
}

#[derive(Deserialize)]
pub(super) struct DiffFile {
    pub old_path: String,
    pub new_path: String,
    #[serde(default)]
    pub new_file: bool,
    #[serde(default)]
    pub renamed_file: bool,
    #[serde(default)]
    pub deleted_file: bool,
    #[serde(default)]
    pub diff: String,
    pub b_mode: Option<String>,
    #[serde(default)]
    pub too_large: bool,
    #[serde(default)]
    pub collapsed: bool,
}

/// The older answer for a merge request's files.
#[derive(Deserialize)]
pub(super) struct Changes {
    pub changes: Vec<DiffFile>,
    #[serde(default)]
    pub overflow: bool,
}

#[derive(Deserialize)]
pub(super) struct Award {
    pub id: u64,
    pub name: String,
    pub user: User,
}

pub(super) fn reaction_name(reaction: Reaction) -> &'static str {
    REACTION_NAMES
        .iter()
        .find(|(known, _)| *known == reaction)
        .map(|(_, name)| *name)
        .unwrap_or_default()
}

pub(super) fn reaction_of(name: &str) -> Option<Reaction> {
    REACTION_NAMES
        .iter()
        .find(|(_, known)| *known == name)
        .map(|(reaction, _)| *reaction)
}

#[derive(Deserialize)]
pub(super) struct Version {
    pub version: String,
}

#[derive(Deserialize)]
pub(super) struct ReviewerState {
    pub user: User,
    pub state: String,
}

#[derive(Deserialize)]
pub(super) struct ApprovedBy {
    pub user: User,
}

#[derive(Deserialize)]
pub(super) struct Approvals {
    #[serde(default)]
    pub approved_by: Vec<ApprovedBy>,
    pub approvals_left: Option<u64>,
}

#[derive(Deserialize)]
pub(super) struct Branch {
    pub commit: BranchCommit,
}

#[derive(Deserialize)]
pub(super) struct BranchCommit {
    pub id: String,
}

#[derive(Deserialize)]
pub(super) struct ProjectLabel {
    pub name: String,
    pub color: Option<String>,
    pub description: Option<String>,
}

impl From<ProjectLabel> for Label {
    fn from(label: ProjectLabel) -> Self {
        LabelWire::Detailed {
            name: label.name,
            color: label.color,
            description: label.description,
        }
        .into()
    }
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum IssueState {
    Opened,
    Closed,
}

#[derive(Deserialize)]
pub(super) struct Issue {
    pub iid: u64,
    pub title: String,
    pub web_url: String,
    pub state: IssueState,
    pub author: Option<User>,
    pub assignee: Option<User>,
    #[serde(default)]
    pub assignees: Vec<User>,
    #[serde(default)]
    pub labels: Vec<String>,
    pub description: Option<String>,
    pub issue_type: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Deserialize)]
pub(super) struct NodeList<T> {
    pub nodes: Vec<T>,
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
pub(super) struct ProjectData<T> {
    pub project: Option<MergeRequestOf<T>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct MergeRequestOf<T> {
    pub merge_request: Option<T>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct HeadPipeline {
    pub head_pipeline: Option<StagedPipeline>,
}

#[derive(Deserialize)]
pub(super) struct StagedPipeline {
    pub sha: Option<String>,
    pub stages: Option<NodeList<Stage>>,
}

#[derive(Deserialize)]
pub(super) struct Stage {
    pub name: Option<String>,
    pub jobs: Option<NodeList<Job>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Job {
    pub name: Option<String>,
    pub status: Option<String>,
    #[serde(default)]
    pub allow_failure: bool,
    pub retried: Option<bool>,
    pub web_path: Option<String>,
    pub started_at: Option<Timestamp>,
    pub finished_at: Option<Timestamp>,
}

#[derive(Deserialize)]
pub(super) struct NoteReactions {
    pub notes: Nodes<NoteAwards>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct NoteAwards {
    /// A global id such as `gid://gitlab/DiffNote/12`.
    pub id: String,
    pub award_emoji: Option<NodeList<GraphAward>>,
}

#[derive(Deserialize)]
pub(super) struct GraphAward {
    pub name: String,
    pub user: Option<GraphUser>,
}

#[derive(Deserialize)]
pub(super) struct GraphUser {
    pub username: String,
}

#[derive(Deserialize)]
pub(super) struct Group {
    pub id: u64,
    pub full_path: String,
    pub name: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct Namespace {
    pub id: u64,
}
