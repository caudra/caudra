//! What a comment box suggests, the projects to clone or publish to, the
//! uploads GitLab markdown links to, and the files a merge request changes.

use serde::Serialize;
use url::Url;

use super::GitLab;
use super::api::{Api, decode, refusal, refusal_message};
use super::collaboration::project_users;
use super::merge_requests::{
    DESCENDING, IIDS, IN, MERGE_REQUESTS, ORDER_BY, PAGE, PER_PAGE, PROJECTS, SEARCH, SORT, TITLE,
    TRUE, UPDATED_AT, changed_file_at, clone_urls, cursor_page, pages, raw_url,
};
use super::wire::{
    DEVELOPER, Group, Issue, IssueState, MergeRequest, Namespace, Project, undrafted,
};
use super::{ISSUE_SIGIL, MERGE_REQUEST_SIGIL};
use crate::IntegrationError;
use crate::connection::Connection;
use crate::media::{Media, MediaRequest, fetch, is_plain_segment};
use crate::model::{
    ChangeRequestRef, NewRepository, Owner, OwnerKind, Page, Participant, Reference, ReferenceKind,
    ReferenceState, RepoRef, RepositorySummary, Side,
};
use crate::references::{MAX_SUGGESTIONS, References};
use crate::repositories::Repositories;
use crate::transport::{Method, StreamResponse};

pub(super) const ISSUES: &str = "issues";
const NAMESPACES: &str = "namespaces";
const GROUPS: &str = "groups";
const UPLOADS: &str = "uploads";
const MEMBERSHIP: &str = "membership";
const LAST_ACTIVITY_AT: &str = "last_activity_at";
const MIN_ACCESS_LEVEL: &str = "min_access_level";
const PATH: &str = "path";
const PUBLIC: &str = "public";
const PRIVATE: &str = "private";
const REPOSITORY_PAGE_SIZE: usize = 30;
const REPOSITORY_PAGE_SIZE_TEXT: &str = "30";
/// The segments before an upload's secret in GitLab's newer upload links,
/// which name the project by id.
const PROJECT_UPLOAD_PREFIX: [&str; 2] = ["-", "project"];
const UPLOAD_SEGMENTS: usize = 3;
const BAD_REQUEST: u16 = 400;
const NAME_TAKEN: &str = "has already been taken";
pub(super) const UNKNOWN_SIGIL: &str = "GitLab has no references with that sigil";
pub(super) const UNKNOWN_OWNER: &str = "That owner is not one GitLab listed";
const UNREADABLE_PATH: &str = "GitLab answered a project path that cannot be read";

#[derive(Serialize)]
struct NewProject<'a> {
    name: &'a str,
    path: &'a str,
    namespace_id: u64,
    visibility: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<&'a str>,
}

impl References for GitLab {
    /// The issue or merge request whose number `query` is, then those whose
    /// titles match it, or the most recently updated when it is empty. A
    /// project with the feature turned off suggests nothing.
    fn references(
        &self,
        connection: &Connection,
        repo: &RepoRef,
        sigil: &str,
        query: &str,
    ) -> Result<Vec<Reference>, IntegrationError> {
        let kind = match sigil {
            ISSUE_SIGIL => ReferenceKind::Issue,
            MERGE_REQUEST_SIGIL => ReferenceKind::ChangeRequest,
            _ => return Err(IntegrationError::Invalid(UNKNOWN_SIGIL.to_owned())),
        };
        let api = Api::new(connection)?;
        let query = query.trim();
        let size = MAX_SUGGESTIONS.to_string();
        let listing = [
            (PER_PAGE, size.as_str()),
            (ORDER_BY, UPDATED_AT),
            (SORT, DESCENDING),
        ];
        let mut lookups = Vec::new();
        if !query.is_empty() && query.bytes().all(|byte| byte.is_ascii_digit()) {
            lookups.push(vec![(IIDS, query)]);
        }
        lookups.push(if query.is_empty() {
            Vec::new()
        } else {
            vec![(SEARCH, query), (IN, TITLE)]
        });
        let mut found: Vec<Reference> = Vec::new();
        for lookup in lookups {
            let params = [listing.as_slice(), &lookup].concat();
            let references = match references_of(&api, repo, kind, &params) {
                Err(IntegrationError::Forbidden(_)) => return Ok(Vec::new()),
                listed => listed?,
            };
            for reference in references {
                if !found.iter().any(|known| known.number == reference.number) {
                    found.push(reference);
                }
            }
        }
        found.truncate(MAX_SUGGESTIONS);
        Ok(found)
    }

    fn mentions(
        &self,
        connection: &Connection,
        repo: &RepoRef,
        query: &str,
    ) -> Result<Vec<Participant>, IntegrationError> {
        Ok(project_users(&Api::new(connection)?, repo, query.trim())?
            .into_iter()
            .take(MAX_SUGGESTIONS)
            .map(Participant::from)
            .collect())
    }
}

impl Repositories for GitLab {
    fn search_repositories(
        &self,
        connection: &Connection,
        query: &str,
        cursor: Option<&str>,
    ) -> Result<Page<RepositorySummary>, IntegrationError> {
        let page = cursor_page(cursor)?;
        let page_text = page.to_string();
        let query = query.trim();
        let mut params = vec![
            (MEMBERSHIP, TRUE),
            (ORDER_BY, LAST_ACTIVITY_AT),
            (SORT, DESCENDING),
            (PER_PAGE, REPOSITORY_PAGE_SIZE_TEXT),
            (PAGE, page_text.as_str()),
        ];
        if !query.is_empty() {
            params.push((SEARCH, query));
        }
        let found: Vec<Project> = Api::new(connection)?.get(&[PROJECTS], &params)?;
        let full = found.len() == REPOSITORY_PAGE_SIZE;
        Ok(Page {
            items: found.into_iter().filter_map(summary).collect(),
            next_cursor: full.then(|| (page + 1).to_string()),
        })
    }

    /// The account's own namespace, then every group where it may create
    /// projects, as a developer may by default.
    fn owners(&self, connection: &Connection) -> Result<Vec<Owner>, IntegrationError> {
        let api = Api::new(connection)?;
        let viewer = api.viewer()?;
        let namespace: Namespace = api.get(&[NAMESPACES, &viewer.username], &[])?;
        let level = DEVELOPER.to_string();
        let groups: Vec<Group> = pages(
            &api,
            &[GROUPS],
            &[(MIN_ACCESS_LEVEL, level.as_str()), (ORDER_BY, PATH)],
        )?;
        Ok([Owner {
            id: namespace.id.to_string(),
            login: viewer.username,
            name: viewer.name,
            kind: OwnerKind::User,
        }]
        .into_iter()
        .chain(groups.into_iter().map(|group| Owner {
            id: group.id.to_string(),
            login: group.full_path,
            name: group.name,
            kind: OwnerKind::Group,
        }))
        .collect())
    }

    fn create_repository(
        &self,
        connection: &Connection,
        repository: &NewRepository,
    ) -> Result<RepositorySummary, IntegrationError> {
        let namespace_id = repository
            .owner
            .parse()
            .map_err(|_| IntegrationError::Invalid(UNKNOWN_OWNER.to_owned()))?;
        let response = Api::new(connection)?.write(
            Method::Post,
            &[PROJECTS],
            &NewProject {
                name: &repository.name,
                path: &repository.name,
                namespace_id,
                visibility: if repository.private { PRIVATE } else { PUBLIC },
                description: repository.description.as_deref(),
            },
        )?;
        if !response.is_success() {
            let message = refusal_message(&response);
            return Err(
                if response.status == BAD_REQUEST && message.contains(NAME_TAKEN) {
                    IntegrationError::Conflict(message)
                } else {
                    refusal(&response)
                },
            );
        }
        connection.forget_answers();
        summary(decode(&response.body)?)
            .ok_or_else(|| IntegrationError::Failed(UNREADABLE_PATH.to_owned()))
    }
}

impl Media for GitLab {
    /// An upload on the connection's host, linked from the project's path,
    /// by project id, or from the host's root as GitLab writes it into
    /// markdown, is read through the API so private projects show too.
    fn media_request(
        &self,
        connection: &Connection,
        repo: &RepoRef,
        url: &Url,
    ) -> Result<Option<MediaRequest>, IntegrationError> {
        let home = Url::parse(&format!("https://{}/", connection.host()))
            .map_err(|error| IntegrationError::Invalid(error.to_string()))?;
        if url.origin() != home.origin() {
            return Ok(None);
        }
        let Some(segments) = url.path_segments().map(Iterator::collect::<Vec<_>>) else {
            return Ok(None);
        };
        let Some(split) = segments.len().checked_sub(UPLOAD_SEGMENTS) else {
            return Ok(None);
        };
        let (prefix, [uploads, secret, file]) = (&segments[..split], &segments[split..]) else {
            return Ok(None);
        };
        let secret_valid =
            !secret.is_empty() && secret.bytes().all(|byte| byte.is_ascii_alphanumeric());
        let plain = is_plain_segment(secret) && is_plain_segment(file);
        if *uploads != UPLOADS || !secret_valid || file.is_empty() || !plain {
            return Ok(None);
        }
        let project = match prefix {
            [] => repo.as_str().to_owned(),
            [dash, project, id]
                if [*dash, *project] == PROJECT_UPLOAD_PREFIX
                    && id.bytes().all(|byte| byte.is_ascii_digit()) =>
            {
                (*id).to_owned()
            }
            _ if prefix.len() == repo.segments().count()
                && prefix
                    .iter()
                    .zip(repo.segments())
                    .all(|(found, own)| found.eq_ignore_ascii_case(own)) =>
            {
                repo.as_str().to_owned()
            }
            _ => return Ok(None),
        };
        let api = Api::new(connection)?;
        let base = api.url(&[PROJECTS, &project, UPLOADS], &[]);
        let source = Url::parse(&format!("{base}/{secret}/{file}"))
            .map_err(|error| IntegrationError::Invalid(error.to_string()))?;
        Ok(api.admits(&source).then_some(MediaRequest {
            url: source,
            credentialed: true,
        }))
    }

    /// The file's bytes at the commit through the API, with the credential,
    /// so a private project's files show too.
    fn revision_media(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        path: &str,
        side: Side,
    ) -> Result<Option<MediaRequest>, IntegrationError> {
        let api = Api::new(connection)?;
        let changed = changed_file_at(&api, change, path)?;
        let revision = match side {
            Side::Old => changed.old,
            Side::New => changed.new,
        };
        Ok(revision.map(|revision| MediaRequest {
            url: raw_url(&api, &change.repo, &revision),
            credentialed: true,
        }))
    }

    fn fetch_media(
        &self,
        connection: &Connection,
        _repo: &RepoRef,
        media: MediaRequest,
        forwarded: &[(&'static str, String)],
    ) -> Result<StreamResponse, IntegrationError> {
        fetch(
            connection,
            media,
            || Ok(Api::new(connection)?.media_credential()),
            forwarded,
        )
    }
}

/// One page of issues or merge requests of `repo` as references.
fn references_of(
    api: &Api<'_>,
    repo: &RepoRef,
    kind: ReferenceKind,
    params: &[(&str, &str)],
) -> Result<Vec<Reference>, IntegrationError> {
    if kind == ReferenceKind::Issue {
        let issues: Vec<Issue> = api.get(&[PROJECTS, repo.as_str(), ISSUES], params)?;
        return Ok(issues
            .into_iter()
            .map(|issue| Reference {
                kind,
                number: issue.iid,
                title: issue.title,
                state: match issue.state {
                    IssueState::Opened => ReferenceState::Open,
                    IssueState::Closed => ReferenceState::Closed,
                },
                draft: false,
                url: issue.web_url,
            })
            .collect());
    }
    let merge_requests: Vec<MergeRequest> =
        api.get(&[PROJECTS, repo.as_str(), MERGE_REQUESTS], params)?;
    Ok(merge_requests
        .into_iter()
        .map(|merge_request| Reference {
            kind,
            number: merge_request.iid,
            title: undrafted(&merge_request.title).to_owned(),
            state: merge_request.state.into(),
            draft: merge_request.is_draft(),
            url: merge_request.web_url,
        })
        .collect())
}

fn summary(project: Project) -> Option<RepositorySummary> {
    Some(RepositorySummary {
        path: RepoRef::parse(&project.path_with_namespace).ok()?,
        clone_urls: clone_urls(&project),
        private: project.visibility.as_deref() != Some(PUBLIC),
        url: project.web_url,
        description: project.description.filter(|text| !text.is_empty()),
        default_branch: project.default_branch.filter(|_| !project.empty_repo),
        updated_at: project.last_activity_at,
    })
}
