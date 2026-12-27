//! Issue trackers: finding an issue and reading it.

use crate::IntegrationError;
use crate::connection::Connection;
use crate::model::{Issue, IssueDetail, Page, RepoRef};

/// How many issues one page of a search holds.
pub const ISSUE_PAGE_SIZE: u32 = 25;
/// The most comments an issue's detail carries.
pub const MAX_ISSUE_COMMENTS: u32 = 100;
/// What an issue's number follows in its key.
const BEFORE_NUMBER: [char; 2] = ['#', '-'];

/// The repository or project that holds the issue `key`: `owner/name` of
/// `owner/name#12`, `PROJ` of `PROJ-12`.
pub fn repository_of(key: &str) -> &str {
    key.rsplit_once(BEFORE_NUMBER)
        .map_or(key, |(repository, _)| repository)
}

pub trait IssueTracker: Send + Sync {
    /// An empty `query` lists the open issues assigned to the connected
    /// account, most recently updated first. Any other finds the issue whose
    /// key it is first, then every issue whose text matches it. `repo` scopes
    /// a tracker whose issues live in repositories, and is ignored by one
    /// whose do not.
    fn search(
        &self,
        connection: &Connection,
        repo: Option<&RepoRef>,
        query: &str,
        cursor: Option<&str>,
    ) -> Result<Page<Issue>, IntegrationError>;

    fn issue(
        &self,
        connection: &Connection,
        repo: Option<&RepoRef>,
        key: &str,
    ) -> Result<IssueDetail, IntegrationError>;
}
