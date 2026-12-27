//! What every integration offers: a description the settings form is drawn
//! from, a probe that checks a credential, and the capabilities it has.

use serde::Serialize;

use crate::IntegrationError;
use crate::change_requests::{
    ChangeRequestBranches, ChangeRequestEditing, ChangeRequestReview, ChangeRequestTriage,
    ChangeRequests, ViewedFiles,
};
use crate::connection::{Connection, Credential, CredentialSource, Host, RequestPolicy, Secret};
use crate::issues::IssueTracker;
use crate::media::Media;
use crate::model::{Account, MergeMethod, ReferenceKind, UpdateMethod};
use crate::references::References;
use crate::repositories::Repositories;
use crate::transport::ApiBase;

const NO_CLI: &str = "This service has no command-line login to use";
const NO_API: &str = "This service offers apps no API to send requests to";

/// One field the settings form asks for when the source is a token.
#[derive(Debug, Serialize)]
pub struct CredentialField {
    pub id: &'static str,
    pub label: &'static str,
    pub secret: bool,
    pub placeholder: &'static str,
}

/// Where the viewed marks on a change request's files are kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewedFilesMode {
    None,
    /// On the service.
    Host,
    /// In this server's state directory.
    Server,
}

/// A character that starts a reference in a comment, such as `#`, and what
/// it names.
#[derive(Debug, Serialize)]
pub struct ReferenceSigil {
    pub sigil: &'static str,
    pub kinds: &'static [ReferenceKind],
}

/// The text shapes rendered markdown turns into links.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AutolinkForm {
    /// A sigil and a number, such as `#12`.
    Number,
    /// A repository path, a sigil and a number, such as `owner/repo#12`.
    RepoNumber,
    /// A commit hash of 7 to 40 hex digits that holds a letter.
    Commit,
    /// `@login`.
    User,
    /// `@org/team`.
    Team,
}

/// One form and the link it becomes. `url` holds the placeholders `{host}`,
/// `{repo}`, `{number}`, `{sha}`, `{login}`, `{org}` and `{team}`.
#[derive(Debug, Serialize)]
pub struct Autolink {
    pub form: AutolinkForm,
    pub sigil: Option<&'static str>,
    pub kinds: &'static [ReferenceKind],
    pub url: &'static str,
}

/// Where a repository keeps change request templates, matched without
/// regard to case.
#[derive(Debug, Serialize)]
pub struct TemplateLocations {
    /// Single template files, the first found wins.
    pub files: &'static [&'static str],
    /// Directories whose every Markdown file is a template.
    pub directories: &'static [&'static str],
    /// The file name listed first among a directory's templates.
    pub preferred: Option<&'static str>,
}

/// What an integration can do, so the web UI shows only what works.
#[derive(Debug, Serialize)]
pub struct Capabilities {
    pub change_requests: bool,
    pub review: bool,
    pub issues: bool,
    /// Whether finding an issue needs a repository.
    pub issues_need_repository: bool,
    pub merge_methods: &'static [MergeMethod],
    pub resolve_threads: bool,
    /// Whether a line comment may span several lines.
    pub comment_ranges: bool,
    pub drafts: bool,
    /// Whether a change request can be opened from the web UI.
    pub create_change_requests: bool,
    /// What the service calls a change request, such as "pull request".
    pub change_request_noun: Option<&'static str>,
    /// Its short form, such as "PR".
    pub change_request_short_noun: Option<&'static str>,
    /// What comes before a change request's number, such as `#`.
    pub change_request_sigil: Option<&'static str>,
    pub reactions: bool,
    pub edit_comments: bool,
    pub delete_comments: bool,
    pub edit_change_requests: bool,
    pub reviewers: bool,
    pub labels: bool,
    pub viewed_files: ViewedFilesMode,
    pub update_methods: &'static [UpdateMethod],
    pub auto_merge: bool,
    pub delete_branch: bool,
    pub revert: bool,
    pub approve_workflows: bool,
    pub mentions: bool,
    pub media: bool,
    pub reference_sigils: &'static [ReferenceSigil],
    pub autolinks: &'static [Autolink],
    /// Whether repositories can be searched to clone and created to
    /// publish to.
    pub repositories: bool,
    pub change_request_templates: TemplateLocations,
}

#[derive(Debug, Serialize)]
pub struct Descriptor {
    pub id: &'static str,
    pub name: &'static str,
    /// `None` when the user must name the host, as for a self-hosted service.
    pub default_host: Option<&'static str>,
    /// When set, the only host this service connects to.
    pub fixed_host: Option<&'static str>,
    pub host_label: &'static str,
    pub host_placeholder: &'static str,
    pub sources: &'static [CredentialSource],
    pub fields: &'static [CredentialField],
    /// Where to create a token, for a help link.
    pub token_url: Option<&'static str>,
    /// The command whose login [`CredentialSource::Cli`] reuses, such as `gh`.
    pub cli_name: Option<&'static str>,
    pub capabilities: Capabilities,
}

/// How a request an app sends through a connection reaches the service: the
/// root of its REST API, which every path joins, and the credential header
/// added on this side of the app.
pub struct ApiAccess {
    pub root: ApiBase,
    pub accept: &'static str,
    pub headers: &'static [(&'static str, &'static str)],
    pub credential_header: &'static str,
    /// The header's whole value.
    pub credential: Secret,
}

/// A service. Every call is blocking: callers run them off their async
/// runtime's threads.
pub trait Integration: Send + Sync {
    fn descriptor(&self) -> &'static Descriptor;

    /// The REST API an app reaches through `connection`, and the credential
    /// it carries there.
    fn authorize(&self, _connection: &Connection) -> Result<ApiAccess, IntegrationError> {
        Err(IntegrationError::Unsupported(NO_API.to_owned()))
    }

    /// How many requests each connection may have in flight, and how long
    /// an answer stays fresh.
    fn request_policy(&self) -> RequestPolicy {
        RequestPolicy::DEFAULT
    }

    /// Who `connection`'s credential signs in as, which also proves it works.
    fn probe(&self, connection: &Connection) -> Result<Account, IntegrationError>;

    /// This machine's command-line login to `host`, read on demand.
    fn cli_credential(&self, _host: &Host) -> Result<Credential, IntegrationError> {
        Err(IntegrationError::Unsupported(NO_CLI.to_owned()))
    }

    fn change_requests(&self) -> Option<&dyn ChangeRequests> {
        None
    }

    fn review(&self) -> Option<&dyn ChangeRequestReview> {
        None
    }

    fn issues(&self) -> Option<&dyn IssueTracker> {
        None
    }

    fn editing(&self) -> Option<&dyn ChangeRequestEditing> {
        None
    }

    fn triage(&self) -> Option<&dyn ChangeRequestTriage> {
        None
    }

    fn branches(&self) -> Option<&dyn ChangeRequestBranches> {
        None
    }

    /// The service's own viewed marks. A descriptor whose `viewed_files` is
    /// `server` answers `None` and the hub keeps the marks.
    fn viewed_files(&self) -> Option<&dyn ViewedFiles> {
        None
    }

    fn references(&self) -> Option<&dyn References> {
        None
    }

    fn repositories(&self) -> Option<&dyn Repositories> {
        None
    }

    /// The repository or project that a request for `path` stays in, as the
    /// path names it. `None` when the request may reach others.
    fn repository_of(&self, _path: &[&str]) -> Option<String> {
        None
    }

    fn media(&self) -> Option<&dyn Media> {
        None
    }
}
