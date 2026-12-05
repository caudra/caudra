//! GitLab.com and self-managed GitLab: the only code that knows GitLab.
//! Reads and writes go through REST under `/api/v4`, with one GraphQL query
//! where it folds a pipeline's jobs into one call. Projects are named by
//! their URL-encoded path, so nested groups need no lookup.

mod api;
mod branches;
mod cli;
mod collaboration;
mod discovery;
mod issues;
mod merge_requests;
mod review;
mod search;
#[cfg(test)]
mod tests;
mod wire;

use crate::IntegrationError;
use crate::change_requests::{
    ChangeRequestBranches, ChangeRequestEditing, ChangeRequestReview, ChangeRequestTriage,
    ChangeRequests,
};
use crate::connection::{Connection, Credential, CredentialSource, Host};
use crate::integration::{
    ApiAccess, Autolink, AutolinkForm, Capabilities, CredentialField, Descriptor, Integration,
    ReferenceSigil, TemplateLocations, ViewedFilesMode,
};
use crate::issues::IssueTracker;
use crate::media::Media;
use crate::model::{Account, MergeMethod, ReferenceKind, UpdateMethod};
use crate::references::References;
use crate::repositories::Repositories;
use api::Api;

const TOKEN_FIELD: &str = "token";
/// Set on a credential read from the glab login when it holds an OAuth
/// token, which goes as a bearer token rather than in `PRIVATE-TOKEN`.
const OAUTH_FIELD: &str = "oauth";
const NAME: &str = "GitLab";
const ISSUE_SIGIL: &str = "#";
const MERGE_REQUEST_SIGIL: &str = "!";
const MENTION_SIGIL: &str = "@";
const ISSUES: &[ReferenceKind] = &[ReferenceKind::Issue];
const MERGE_REQUESTS: &[ReferenceKind] = &[ReferenceKind::ChangeRequest];
const ISSUE_URL: &str = "https://{host}/{repo}/-/issues/{number}";
const MERGE_REQUEST_URL: &str = "https://{host}/{repo}/-/merge_requests/{number}";

static DESCRIPTOR: Descriptor = Descriptor {
    id: "gitlab",
    name: NAME,
    default_host: Some("gitlab.com"),
    fixed_host: None,
    host_label: "Host",
    host_placeholder: "gitlab.com",
    sources: &[CredentialSource::Token, CredentialSource::Cli],
    fields: &[CredentialField {
        id: TOKEN_FIELD,
        label: "Personal access token with the api scope, or read_api to only read",
        secret: true,
        placeholder: "glpat-...",
    }],
    token_url: Some("https://{host}/-/user_settings/personal_access_tokens?name=Caudra&scopes=api"),
    cli_name: Some("glab"),
    capabilities: Capabilities {
        change_requests: true,
        review: true,
        issues: true,
        issues_need_repository: true,
        merge_methods: &[MergeMethod::Merge, MergeMethod::Squash, MergeMethod::Rebase],
        resolve_threads: true,
        comment_ranges: true,
        drafts: true,
        create_change_requests: true,
        change_request_noun: Some("merge request"),
        change_request_short_noun: Some("MR"),
        change_request_sigil: Some(MERGE_REQUEST_SIGIL),
        reactions: true,
        edit_comments: true,
        delete_comments: true,
        edit_change_requests: true,
        reviewers: true,
        labels: true,
        viewed_files: ViewedFilesMode::Server,
        update_methods: &[UpdateMethod::Rebase],
        auto_merge: true,
        delete_branch: true,
        revert: false,
        approve_workflows: false,
        mentions: true,
        media: true,
        reference_sigils: &[
            ReferenceSigil {
                sigil: ISSUE_SIGIL,
                kinds: ISSUES,
            },
            ReferenceSigil {
                sigil: MERGE_REQUEST_SIGIL,
                kinds: MERGE_REQUESTS,
            },
        ],
        autolinks: &[
            Autolink {
                form: AutolinkForm::Number,
                sigil: Some(ISSUE_SIGIL),
                kinds: ISSUES,
                url: ISSUE_URL,
            },
            Autolink {
                form: AutolinkForm::Number,
                sigil: Some(MERGE_REQUEST_SIGIL),
                kinds: MERGE_REQUESTS,
                url: MERGE_REQUEST_URL,
            },
            Autolink {
                form: AutolinkForm::RepoNumber,
                sigil: Some(ISSUE_SIGIL),
                kinds: ISSUES,
                url: ISSUE_URL,
            },
            Autolink {
                form: AutolinkForm::RepoNumber,
                sigil: Some(MERGE_REQUEST_SIGIL),
                kinds: MERGE_REQUESTS,
                url: MERGE_REQUEST_URL,
            },
            Autolink {
                form: AutolinkForm::Commit,
                sigil: None,
                kinds: &[ReferenceKind::Commit],
                url: "https://{host}/{repo}/-/commit/{sha}",
            },
            Autolink {
                form: AutolinkForm::User,
                sigil: Some(MENTION_SIGIL),
                kinds: &[ReferenceKind::User],
                url: "https://{host}/{login}",
            },
            Autolink {
                form: AutolinkForm::Team,
                sigil: Some(MENTION_SIGIL),
                kinds: &[ReferenceKind::Team],
                url: "https://{host}/{org}/{team}",
            },
        ],
        repositories: true,
        change_request_templates: TemplateLocations {
            files: &[],
            directories: &[".gitlab/merge_request_templates"],
            preferred: Some("Default.md"),
        },
    },
};

pub struct GitLab;

impl Integration for GitLab {
    fn descriptor(&self) -> &'static Descriptor {
        &DESCRIPTOR
    }

    fn authorize(&self, connection: &Connection) -> Result<ApiAccess, IntegrationError> {
        Ok(Api::new(connection)?.access())
    }

    fn probe(&self, connection: &Connection) -> Result<Account, IntegrationError> {
        Ok(Api::new(connection)?.viewer()?.into())
    }

    fn cli_credential(&self, host: &Host) -> Result<Credential, IntegrationError> {
        cli::glab_credential(cli::GLAB.as_ref(), host)
    }

    fn change_requests(&self) -> Option<&dyn ChangeRequests> {
        Some(self)
    }

    fn review(&self) -> Option<&dyn ChangeRequestReview> {
        Some(self)
    }

    fn issues(&self) -> Option<&dyn IssueTracker> {
        Some(self)
    }

    fn editing(&self) -> Option<&dyn ChangeRequestEditing> {
        Some(self)
    }

    fn triage(&self) -> Option<&dyn ChangeRequestTriage> {
        Some(self)
    }

    fn branches(&self) -> Option<&dyn ChangeRequestBranches> {
        Some(self)
    }

    fn references(&self) -> Option<&dyn References> {
        Some(self)
    }

    fn repositories(&self) -> Option<&dyn Repositories> {
        Some(self)
    }

    fn media(&self) -> Option<&dyn Media> {
        Some(self)
    }
}
