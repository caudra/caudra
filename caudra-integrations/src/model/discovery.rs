//! Finding things on a service: references to type into a comment,
//! repositories to clone or publish to, and change requests across
//! repositories.

use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::{ChangeRequest, ChangeRequestRef, Mergeable, RepoRef};
use crate::{IntegrationError, Reason};

/// The most repositories one search covers.
pub const MAX_SEARCH_REPOS: usize = 100;
/// The most qualifier values, such as labels and the author, one search
/// sends.
pub const MAX_SEARCH_VALUES: usize = 10;
/// The longest text or qualifier value one search sends, in characters.
pub const MAX_SEARCH_VALUE_CHARS: usize = 200;
pub const DEFAULT_SEARCH_LIMIT: u32 = 50;
pub const MAX_SEARCH_LIMIT: u32 = 100;
/// The most change requests one stats call counts.
pub const MAX_STATS: usize = 100;
const NO_REPOS: &str = "A search needs at least one repository";
const TOO_MANY_REPOS: &str = "A search covers at most 100 repositories";
const TOO_MANY_VALUES: &str = "A search takes at most 10 qualifier values";
const VALUE_TOO_LONG: &str = "A search value is at most 200 characters long";
const BAD_LIMIT: &str = "A search answers between 1 and 100 change requests at a time";
const NO_STATS: &str = "Stats need at least one change request";
const TOO_MANY_STATS: &str = "Stats count at most 100 change requests at a time";

/// What a reference, autolink or sigil names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceKind {
    Issue,
    ChangeRequest,
    Commit,
    User,
    Team,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceState {
    Open,
    Closed,
    Merged,
}

/// An issue or change request a sigil and number name, such as `#12`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reference {
    pub kind: ReferenceKind,
    pub number: u64,
    pub title: String,
    pub state: ReferenceState,
    pub draft: bool,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloneUrls {
    pub https: String,
    /// `None` where the service does not offer SSH.
    pub ssh: Option<String>,
}

/// A repository found to clone, or just created.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepositorySummary {
    pub path: RepoRef,
    pub description: Option<String>,
    pub private: bool,
    pub url: String,
    pub clone_urls: CloneUrls,
    /// `None` for an empty repository.
    pub default_branch: Option<String>,
    pub updated_at: Option<Timestamp>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnerKind {
    User,
    /// An organization or group.
    Group,
}

/// An account the signed-in user may create repositories under.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owner {
    /// What [`NewRepository::owner`] names it by.
    pub id: String,
    pub login: String,
    pub name: Option<String>,
    pub kind: OwnerKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewRepository {
    /// An [`Owner::id`].
    pub owner: String,
    pub name: String,
    pub private: bool,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchState {
    #[default]
    Open,
    Closed,
    Merged,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Involvement {
    #[default]
    All,
    /// Asked to review, or reviewed.
    Reviewing,
    Authored,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewFilter {
    None,
    Required,
    Approved,
    ChangesRequested,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChecksFilter {
    Pending,
    Success,
    Failure,
}

/// Change requests across repositories of one host, most recently updated
/// first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchQuery {
    pub repos: Vec<RepoRef>,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub state: SearchState,
    #[serde(default)]
    pub involvement: Involvement,
    /// Any of these labels.
    #[serde(default)]
    pub labels: Vec<String>,
    /// None of these labels.
    #[serde(default)]
    pub exclude_labels: Vec<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub draft: Option<bool>,
    #[serde(default)]
    pub review: Option<ReviewFilter>,
    #[serde(default)]
    pub checks: Option<ChecksFilter>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default = "default_search_limit")]
    pub limit: u32,
}

fn default_search_limit() -> u32 {
    DEFAULT_SEARCH_LIMIT
}

impl SearchQuery {
    pub fn check(&self) -> Result<(), IntegrationError> {
        let invalid = |message: &str| Err(IntegrationError::Invalid(message.to_owned()));
        if self.repos.is_empty() {
            return invalid(NO_REPOS);
        }
        if self.repos.len() > MAX_SEARCH_REPOS {
            return invalid(TOO_MANY_REPOS);
        }
        let values: Vec<&str> = self
            .labels
            .iter()
            .chain(&self.exclude_labels)
            .chain(&self.author)
            .map(String::as_str)
            .collect();
        if values.len() > MAX_SEARCH_VALUES {
            return invalid(TOO_MANY_VALUES);
        }
        if values
            .iter()
            .copied()
            .chain([self.text.as_str()])
            .any(|value| value.chars().count() > MAX_SEARCH_VALUE_CHARS)
        {
            return invalid(VALUE_TOO_LONG);
        }
        if !(1..=MAX_SEARCH_LIMIT).contains(&self.limit) {
            return invalid(BAD_LIMIT);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchEntry {
    #[serde(flatten)]
    pub change: ChangeRequest,
    pub repo: RepoRef,
    /// Whether the signed-in account is asked to review it.
    pub review_requested: bool,
    /// `None` when the service does not say in a listing.
    #[serde(default)]
    pub mergeable: Option<Mergeable>,
}

/// Why one repository of a search gave no answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoError {
    pub error: String,
    pub reason: Reason,
    pub retry_at: Option<Timestamp>,
}

impl From<&IntegrationError> for RepoError {
    fn from(error: &IntegrationError) -> Self {
        Self {
            error: error.to_string(),
            reason: error.reason(),
            retry_at: error.retry_at(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResult {
    pub entries: Vec<SearchEntry>,
    /// Keyed by repository path.
    pub errors_by_repo: BTreeMap<String, RepoError>,
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatsQuery {
    pub items: Vec<ChangeRequestRef>,
}

impl StatsQuery {
    pub fn check(&self) -> Result<(), IntegrationError> {
        match self.items.len() {
            0 => Err(IntegrationError::Invalid(NO_STATS.to_owned())),
            count if count > MAX_STATS => Err(IntegrationError::Invalid(TOO_MANY_STATS.to_owned())),
            _ => Ok(()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeStats {
    #[serde(flatten)]
    pub change: ChangeRequestRef,
    pub additions: Option<u64>,
    pub deletions: Option<u64>,
    pub changed_files: Option<u64>,
}
