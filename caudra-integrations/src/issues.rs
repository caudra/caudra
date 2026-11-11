//! Issue trackers: finding an issue and reading it.

use crate::IntegrationError;
use crate::connection::Connection;
use crate::model::{Issue, IssueDetail, IssueQuery, Page, RepoRef};

pub trait IssueTracker: Send + Sync {
    fn search(
        &self,
        connection: &Connection,
        query: &IssueQuery,
    ) -> Result<Page<Issue>, IntegrationError>;

    fn issue(
        &self,
        connection: &Connection,
        key: &str,
        repo: Option<&RepoRef>,
    ) -> Result<IssueDetail, IntegrationError>;
}
