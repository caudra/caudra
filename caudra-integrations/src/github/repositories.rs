//! Repositories to clone, found by name or the account's own, and created
//! under the account or one of its organizations.

use serde::Serialize;
use serde_json::Map;

use super::GitHub;
use super::api::{Api, decode, refusal_message};
use super::queries::{OWNERS, REPOSITORY_SEARCH, VIEWER_REPOSITORIES};
use super::search::quoted;
use super::wire::{
    CreatedRepository, OwnersViewer, RepositorySearchData, RepositorySearchNode, ViewerData,
    ViewerRepositories,
};
use crate::IntegrationError;
use crate::connection::Connection;
use crate::model::{NewRepository, Owner, OwnerKind, Page, RepositorySummary};
use crate::repositories::Repositories;
use crate::transport::Method;

const PAGE_SIZE: u32 = 30;
const IN_NAME: &str = "in:name";
const USER: &str = "user";
const ORGS: &str = "orgs";
const REPOS: &str = "repos";
/// How an [`Owner::id`] names the signed-in account.
const USER_PREFIX: &str = "user:";
/// How an [`Owner::id`] names an organization.
const ORG_PREFIX: &str = "org:";
const UNPROCESSABLE: u16 = 422;
/// How GitHub words a 422 for a name the owner already has.
const ALREADY_EXISTS: &str = "already exists";
pub(super) const NAME_TAKEN: &str = "A repository with that name already exists";
pub(super) const UNKNOWN_OWNER: &str = "Pick an owner from the list of accounts";

#[derive(Serialize)]
struct PageVariables<'a> {
    first: u32,
    after: Option<&'a str>,
}

#[derive(Serialize)]
struct SearchVariables<'a> {
    query: &'a str,
    first: u32,
    after: Option<&'a str>,
}

#[derive(Serialize)]
struct CreateBody<'a> {
    name: &'a str,
    private: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<&'a str>,
}

impl Repositories for GitHub {
    fn search_repositories(
        &self,
        connection: &Connection,
        query: &str,
        cursor: Option<&str>,
    ) -> Result<Page<RepositorySummary>, IntegrationError> {
        let api = Api::new(connection)?;
        let Some(wanted) = quoted(query) else {
            let data: ViewerData<ViewerRepositories> = api.query(
                &VIEWER_REPOSITORIES,
                &PageVariables {
                    first: PAGE_SIZE,
                    after: cursor,
                },
            )?;
            let found = data.viewer.repositories;
            return Ok(Page {
                items: found
                    .nodes
                    .into_iter()
                    .filter_map(|node| node.summary())
                    .collect(),
                next_cursor: found.page_info.cursor(),
            });
        };
        let text = format!("{wanted} {IN_NAME}");
        let data: RepositorySearchData = api.query(
            &REPOSITORY_SEARCH,
            &SearchVariables {
                query: &text,
                first: PAGE_SIZE,
                after: cursor,
            },
        )?;
        let found = data.search;
        Ok(Page {
            items: found
                .nodes
                .into_iter()
                .filter_map(|node| match node {
                    RepositorySearchNode::Repository(node) => node.summary(),
                    RepositorySearchNode::Other => None,
                })
                .collect(),
            next_cursor: found.page_info.cursor(),
        })
    }

    fn owners(&self, connection: &Connection) -> Result<Vec<Owner>, IntegrationError> {
        let data: ViewerData<OwnersViewer> = Api::new(connection)?.query(&OWNERS, &Map::new())?;
        let viewer = data.viewer;
        let organizations = viewer
            .organizations
            .nodes
            .into_iter()
            .filter(|organization| organization.viewer_can_create_repositories)
            .map(|organization| Owner {
                id: format!("{ORG_PREFIX}{}", organization.login),
                login: organization.login,
                name: organization.name,
                kind: OwnerKind::Group,
            });
        Ok([Owner {
            id: format!("{USER_PREFIX}{}", viewer.login),
            login: viewer.login,
            name: viewer.name,
            kind: OwnerKind::User,
        }]
        .into_iter()
        .chain(organizations)
        .collect())
    }

    fn create_repository(
        &self,
        connection: &Connection,
        repository: &NewRepository,
    ) -> Result<RepositorySummary, IntegrationError> {
        let path: Vec<&str> = if repository.owner.starts_with(USER_PREFIX) {
            vec![USER, REPOS]
        } else if let Some(organization) = repository
            .owner
            .strip_prefix(ORG_PREFIX)
            .filter(|organization| !organization.is_empty())
        {
            vec![ORGS, organization, REPOS]
        } else {
            return Err(IntegrationError::Invalid(UNKNOWN_OWNER.to_owned()));
        };
        let response = Api::new(connection)?.write(
            Method::Post,
            &path,
            &CreateBody {
                name: &repository.name,
                private: repository.private,
                description: repository
                    .description
                    .as_deref()
                    .filter(|description| !description.is_empty()),
            },
        )?;
        if !response.is_success() {
            let message = refusal_message(&response);
            if response.status == UNPROCESSABLE
                && message.to_ascii_lowercase().contains(ALREADY_EXISTS)
            {
                return Err(IntegrationError::Conflict(NAME_TAKEN.to_owned()));
            }
            return Err(IntegrationError::from_status(response.status, message));
        }
        connection.forget_answers();
        decode::<CreatedRepository>(&response.body)?.summary()
    }
}
