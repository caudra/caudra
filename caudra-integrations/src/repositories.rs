//! Repositories on a service: finding one to clone, and creating one to
//! publish a project to.

use crate::IntegrationError;
use crate::connection::Connection;
use crate::model::{NewRepository, Owner, Page, RepositorySummary};

pub trait Repositories: Send + Sync {
    /// Repositories the signed-in account can reach whose name matches
    /// `query`, most recently updated first. An empty query lists its own.
    fn search_repositories(
        &self,
        connection: &Connection,
        query: &str,
        cursor: Option<&str>,
    ) -> Result<Page<RepositorySummary>, IntegrationError>;

    /// The signed-in account first, then every group it may create
    /// repositories in.
    fn owners(&self, connection: &Connection) -> Result<Vec<Owner>, IntegrationError>;

    /// Refused with [`IntegrationError::Conflict`] when the name is taken.
    fn create_repository(
        &self,
        connection: &Connection,
        repository: &NewRepository,
    ) -> Result<RepositorySummary, IntegrationError>;
}
