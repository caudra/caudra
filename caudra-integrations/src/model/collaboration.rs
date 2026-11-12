//! Who takes part in a change request and how: reactions, labels, reviewers,
//! the viewer's permissions, and the edits a participant makes.

use serde::{Deserialize, Serialize};

use super::{MergeMethod, Person};

/// The reactions a code host offers on a description, comment or review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reaction {
    ThumbsUp,
    ThumbsDown,
    Laugh,
    Hooray,
    Confused,
    Heart,
    Rocket,
    Eyes,
}

/// Everyone who gave one reaction to one subject.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReactionGroup {
    pub reaction: Reaction,
    pub count: u64,
    /// Whether the signed-in account is among them.
    pub viewer_reacted: bool,
    /// The logins of at most the first three, for a tooltip.
    pub users: Vec<String>,
}

/// One reaction to add or take back. `subject` is the id of a comment or
/// review of the change request, or `None` for its description.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReactionChange {
    pub subject: Option<String>,
    pub reaction: Reaction,
    pub on: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Label {
    pub name: String,
    /// Six hex digits without `#`, where the service gives a colour.
    pub color: Option<String>,
    pub description: Option<String>,
}

/// Labels to put on a change request and labels to take off it, by name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LabelChange {
    #[serde(default)]
    pub add: Vec<String>,
    #[serde(default)]
    pub remove: Vec<String>,
}

/// A user, or a team when `team` is set, whose `login` is then `org/team`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Participant {
    pub login: String,
    pub name: Option<String>,
    pub team: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewerOutcome {
    /// Asked to review and has not yet.
    Requested,
    Approved,
    ChangesRequested,
    Commented,
    Dismissed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reviewer {
    #[serde(flatten)]
    pub participant: Participant,
    pub outcome: ReviewerOutcome,
}

/// Who to ask for a review, or whose request to take back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewerTarget {
    pub login: String,
    pub team: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewerChange {
    #[serde(default)]
    pub add: Vec<ReviewerTarget>,
    #[serde(default)]
    pub remove: Vec<ReviewerTarget>,
}

/// Candidates a picker filters, and whether the service had more than it
/// listed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listing<T> {
    pub items: Vec<T>,
    pub truncated: bool,
}

/// What the signed-in account may do to one change request beyond
/// [`super::Permissions`]. A service that does not say leaves every field
/// false.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Viewer {
    pub can_update: bool,
    pub can_merge: bool,
    pub can_triage: bool,
    pub can_update_branch: bool,
    pub can_delete_branch: bool,
    pub can_approve_workflows: bool,
    pub is_author: bool,
}

/// Auto-merge armed on a change request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoMerge {
    pub method: MergeMethod,
    pub enabled_by: Option<Person>,
}

/// A new title, a new description, or both.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeRequestEdit {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
}
