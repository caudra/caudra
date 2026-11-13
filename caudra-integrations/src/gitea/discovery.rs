//! What a comment box suggests, the repositories to clone or publish to,
//! the attachments and files markdown links to, and either side of a file a
//! pull request changes.

use serde::Serialize;
use url::Url;

use super::api::{
    Api, FIRST_PAGE, MAX_PAGES, REPOS, USER, cursor_page, decode, path_segments, repo_path,
};
use super::collaboration::ORGS;
use super::issues::QUERY;
use super::pulls::{ALL, ISSUES, RECENT_UPDATE, SORT, STATE, changed_file_at};
use super::search::in_batches;
use super::wire::{
    Issue, Organization, OrganizationPermissions, RepoReply, RepoSearch, User, is_drafted,
    undrafted,
};
use super::{Flavor, Forge, NUMBER_SIGIL};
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

const OWNER_SEPARATOR: char = '/';
const UNKNOWN_OWNER: &str = "Choose your account or one of your organizations as the owner";
const ASSIGNEES: &str = "assignees";
const SEARCH: &str = "search";
const USERS: &str = "users";
const PERMISSIONS: &str = "permissions";
const MEDIA: &str = "media";
const REF: &str = "ref";
const LIMIT: &str = "limit";
const PAGE: &str = "page";
const UID: &str = "uid";
const ORDER: &str = "order";
const UPDATED: &str = "updated";
const DESCENDING: &str = "desc";
const HTTPS: &str = "https";
const PORT_SEPARATOR: char = ':';
const ATTACHMENTS: &str = "attachments";
const RELEASES: &str = "releases";
const RAW: &str = "raw";
/// The root both products serve their API under, never a repository owner.
const API_PATH: &str = "api";
const REPO_PUNCTUATION: [char; 3] = ['-', '_', '.'];
const CURRENT_DIRECTORY: &str = ".";
const PARENT_DIRECTORY: &str = "..";
/// The lengths of a UUID's groups of hex digits, between hyphens.
const UUID_GROUPS: [usize; 5] = [8, 4, 4, 4, 12];
const UUID_SEPARATOR: char = '-';
const CONTENT_TYPE: &str = "content-type";
const HTML: &str = "text/html";
const REPOSITORY_PAGE_SIZE: usize = 30;
const UNREADABLE_PATH: &str = "The server answered a repository path that cannot be read";
pub(super) const NOT_MEDIA: &str =
    "The server answered with a web page, so the file needs a sign-in it does not have";

#[derive(Serialize)]
struct NewRepo<'a> {
    name: &'a str,
    private: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<&'a str>,
}

impl References for Forge {
    /// The issue or pull request whose number `query` is, then those whose
    /// text matches it, or the most recent when it is empty.
    fn references(
        &self,
        connection: &Connection,
        repo: &RepoRef,
        sigil: &str,
        query: &str,
    ) -> Result<Vec<Reference>, IntegrationError> {
        if sigil != NUMBER_SIGIL {
            return Err(IntegrationError::Invalid(format!(
                "{} has no references with that sigil",
                self.descriptor.name
            )));
        }
        let api = Api::new(connection)?;
        let query = query.trim();
        let mut found: Vec<Reference> = Vec::new();
        if !query.is_empty() && query.bytes().all(|byte| byte.is_ascii_digit()) {
            match api.get::<Issue>(&repo_path(repo, &[ISSUES, query])?, &[]) {
                Ok(issue) => found.push(reference(issue)),
                Err(IntegrationError::NotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
        let mut params = vec![(STATE, ALL)];
        if !query.is_empty() {
            params.push((QUERY, query));
        }
        if self.flavor == Flavor::Forgejo {
            params.push((SORT, RECENT_UPDATE));
        }
        let listed = api.page::<Issue>(
            &repo_path(repo, &[ISSUES])?,
            &params,
            FIRST_PAGE,
            MAX_SUGGESTIONS,
        );
        let listed = match listed {
            Ok(listed) => listed.items,
            Err(IntegrationError::NotFound(_) | IntegrationError::Forbidden(_)) => Vec::new(),
            Err(error) => return Err(error),
        };
        for issue in listed {
            if !found.iter().any(|known| known.number == issue.number) {
                found.push(reference(issue));
            }
        }
        found.truncate(MAX_SUGGESTIONS);
        Ok(found)
    }

    /// Neither product offers a list of who may be mentioned, so it is
    /// those the repository's issues may be assigned to.
    fn mentions(
        &self,
        connection: &Connection,
        repo: &RepoRef,
        query: &str,
    ) -> Result<Vec<Participant>, IntegrationError> {
        let people: Vec<User> = Api::new(connection)?.get(&repo_path(repo, &[ASSIGNEES])?, &[])?;
        let needle = query.trim().to_lowercase();
        Ok(people
            .into_iter()
            .map(Participant::from)
            .filter(|person| {
                [Some(&person.login), person.name.as_ref()]
                    .into_iter()
                    .flatten()
                    .any(|text| text.to_lowercase().contains(&needle))
            })
            .take(MAX_SUGGESTIONS)
            .collect())
    }
}

impl Repositories for Forge {
    /// The account's own and those it takes part in when `query` is empty,
    /// else every repository it can see whose name matches.
    fn search_repositories(
        &self,
        connection: &Connection,
        query: &str,
        cursor: Option<&str>,
    ) -> Result<Page<RepositorySummary>, IntegrationError> {
        let api = Api::new(connection)?;
        let page_number = cursor_page(cursor)?;
        let page = page_number.to_string();
        let limit = REPOSITORY_PAGE_SIZE.to_string();
        let query = query.trim();
        let viewer = if query.is_empty() {
            Some(api.viewer()?.id.to_string())
        } else {
            None
        };
        let mut params = vec![
            (SORT, UPDATED),
            (ORDER, DESCENDING),
            (LIMIT, limit.as_str()),
            (PAGE, page.as_str()),
        ];
        match &viewer {
            Some(id) => params.push((UID, id)),
            None => params.push((QUERY, query)),
        }
        let found: RepoSearch = api.get(&[REPOS, SEARCH], &params)?;
        let full = found.data.len() >= REPOSITORY_PAGE_SIZE;
        Ok(Page {
            items: found
                .data
                .into_iter()
                .filter_map(RepoReply::summary)
                .collect(),
            next_cursor: full.then(|| (page_number + 1).to_string()),
        })
    }

    /// The account first, then each organization that lets it create
    /// repositories. One whose permissions cannot be read is offered, and
    /// the server decides when a repository is created there.
    fn owners(&self, connection: &Connection) -> Result<Vec<Owner>, IntegrationError> {
        let api = Api::new(connection)?;
        let viewer = api.viewer()?;
        let (organizations, _) = api.pages::<Organization>(&[USER, ORGS], &[], MAX_PAGES)?;
        let allowed = in_batches(&organizations, self.policy.max_in_flight, |organization| {
            api.get::<OrganizationPermissions>(
                &[USERS, &viewer.login, ORGS, &organization.name, PERMISSIONS],
                &[],
            )
        });
        let mut owners = vec![Owner {
            id: viewer.login.clone(),
            name: Some(viewer.full_name).filter(|name| !name.is_empty()),
            login: viewer.login,
            kind: OwnerKind::User,
        }];
        for (organization, allowed) in organizations.into_iter().zip(allowed) {
            let creates = match allowed {
                Ok(permissions) => permissions.can_create_repository,
                Err(error @ IntegrationError::Unauthorized(_)) => return Err(error),
                Err(_) => true,
            };
            if creates {
                owners.push(Owner {
                    id: organization.name.clone(),
                    name: Some(organization.full_name).filter(|name| !name.is_empty()),
                    login: organization.name,
                    kind: OwnerKind::Group,
                });
            }
        }
        Ok(owners)
    }

    fn create_repository(
        &self,
        connection: &Connection,
        repository: &NewRepository,
    ) -> Result<RepositorySummary, IntegrationError> {
        let api = Api::new(connection)?;
        let viewer = api.viewer()?;
        if repository.owner.contains(OWNER_SEPARATOR) {
            return Err(IntegrationError::Invalid(UNKNOWN_OWNER.to_owned()));
        }
        RepoRef::parse(&repository.owner)
            .map_err(|_| IntegrationError::Invalid(UNKNOWN_OWNER.to_owned()))?;
        let segments = if repository.owner.eq_ignore_ascii_case(&viewer.login) {
            vec![USER, REPOS]
        } else {
            vec![ORGS, repository.owner.as_str(), REPOS]
        };
        let response = api.write(
            Method::Post,
            &segments,
            &NewRepo {
                name: &repository.name,
                private: repository.private,
                description: repository.description.as_deref(),
            },
        )?;
        if !response.is_success() {
            return Err(api.refusal(&response));
        }
        decode::<RepoReply>(&response.body)?
            .summary()
            .ok_or_else(|| IntegrationError::Failed(UNREADABLE_PATH.to_owned()))
    }
}

impl Media for Forge {
    /// An attachment, or a file of a repository read raw, on the
    /// connection's own host, with the token so private repositories show
    /// too.
    fn media_request(
        &self,
        connection: &Connection,
        _repo: &RepoRef,
        url: &Url,
    ) -> Result<Option<MediaRequest>, IntegrationError> {
        Ok(resolve(connection.host().as_str(), url))
    }

    /// The file's bytes at the commit through the API, with the token.
    fn revision_media(
        &self,
        connection: &Connection,
        change: &ChangeRequestRef,
        path: &str,
        side: Side,
    ) -> Result<Option<MediaRequest>, IntegrationError> {
        let api = Api::new(connection)?;
        let changed = changed_file_at(&api, change, path)?;
        let Some((path, commit)) = changed.side(side) else {
            return Ok(None);
        };
        let mut rest = vec![MEDIA];
        rest.extend(path_segments(path)?);
        Ok(Some(MediaRequest {
            url: api.url(&repo_path(&change.repo, &rest)?, &[(REF, commit)]),
            credentialed: true,
        }))
    }

    /// A web page in place of the file, such as the sign-in page an
    /// attachment the token may not read redirects to, is refused rather
    /// than shown.
    fn fetch_media(
        &self,
        connection: &Connection,
        _repo: &RepoRef,
        media: MediaRequest,
        forwarded: &[(&'static str, String)],
    ) -> Result<StreamResponse, IntegrationError> {
        let response = fetch(
            connection,
            media,
            || Ok(Api::new(connection)?.media_credential()),
            forwarded,
        )?;
        let html = response
            .header(CONTENT_TYPE)
            .is_some_and(|kind| kind.trim().to_ascii_lowercase().starts_with(HTML));
        if html {
            return Err(IntegrationError::NotFound(NOT_MEDIA.to_owned()));
        }
        Ok(response)
    }
}

fn reference(issue: Issue) -> Reference {
    let state = match &issue.pull_request {
        Some(pull) if pull.merged => ReferenceState::Merged,
        _ if issue.done() => ReferenceState::Closed,
        _ => ReferenceState::Open,
    };
    match issue.pull_request {
        Some(pull) => Reference {
            kind: ReferenceKind::ChangeRequest,
            number: issue.number,
            draft: pull.draft || is_drafted(&issue.title),
            title: undrafted(&issue.title).to_owned(),
            state,
            url: issue.html_url,
        },
        None => Reference {
            kind: ReferenceKind::Issue,
            number: issue.number,
            title: issue.title,
            state,
            draft: false,
            url: issue.html_url,
        },
    }
}

/// How to fetch `url` for a connection to `host`, or `None` when the
/// server does not host it as media: an attachment by its UUID, or a file
/// of a repository read raw.
pub(super) fn resolve(host: &str, url: &Url) -> Option<MediaRequest> {
    if url.scheme() != HTTPS || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let authority = match url.port() {
        Some(port) => format!("{}{PORT_SEPARATOR}{port}", url.host_str()?),
        None => url.host_str()?.to_owned(),
    };
    if authority != host {
        return None;
    }
    let segments: Vec<&str> = url.path_segments()?.collect();
    if !segments.iter().all(|segment| is_plain_segment(segment)) {
        return None;
    }
    let hosted = match segments.as_slice() {
        [attachments, id] => *attachments == ATTACHMENTS && is_uuid(id),
        [owner, name, attachments, id] => {
            is_repository(owner, name) && *attachments == ATTACHMENTS && is_uuid(id)
        }
        [owner, name, releases, attachments, id] => {
            is_repository(owner, name)
                && *releases == RELEASES
                && *attachments == ATTACHMENTS
                && is_uuid(id)
        }
        [owner, name, kind, file @ ..] => {
            is_repository(owner, name)
                && [RAW, MEDIA].contains(kind)
                && file.len() >= 2
                && file.iter().all(|segment| is_path_segment(segment))
        }
        _ => false,
    };
    hosted.then(|| {
        let mut url = url.clone();
        url.set_query(None);
        url.set_fragment(None);
        MediaRequest {
            url,
            credentialed: true,
        }
    })
}

fn is_repository(owner: &str, name: &str) -> bool {
    is_name(owner) && !owner.eq_ignore_ascii_case(API_PATH) && is_name(name)
}

fn is_name(segment: &str) -> bool {
    is_path_segment(segment)
        && segment
            .chars()
            .all(|char| char.is_ascii_alphanumeric() || REPO_PUNCTUATION.contains(&char))
}

fn is_path_segment(segment: &str) -> bool {
    !segment.is_empty() && segment != CURRENT_DIRECTORY && segment != PARENT_DIRECTORY
}

/// Whether `segment` is a UUID as both products name attachments by:
/// lowercase or uppercase hex digits in groups of 8, 4, 4, 4 and 12.
fn is_uuid(segment: &str) -> bool {
    let groups: Vec<&str> = segment.split(UUID_SEPARATOR).collect();
    groups.len() == UUID_GROUPS.len()
        && groups.iter().zip(UUID_GROUPS).all(|(group, length)| {
            group.len() == length && group.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
}
