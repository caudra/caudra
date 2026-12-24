//! GitHub and GitHub Enterprise Server: the only code that knows GitHub.
//! Reads go through REST where it answers in one call and GraphQL where it
//! folds several into one, such as a pull request with its checks summary,
//! review decision and the viewer's permissions. Writes use whichever of the
//! two offers the action.

mod api;
mod branches;
mod editing;
mod issues;
mod media;
mod pulls;
mod queries;
mod references;
mod repositories;
mod review;
mod search;
#[cfg(test)]
mod tests;
mod triage;
mod viewed;
mod wire;

use std::io::ErrorKind;
use std::process::Command;
use std::time::Duration;

use caudra_terminal_host::bounded_process::{self, ProcessError};

use crate::IntegrationError;
use crate::change_requests::{
    ChangeRequestBranches, ChangeRequestEditing, ChangeRequestReview, ChangeRequestTriage,
    ChangeRequests, ViewedFiles,
};
use crate::connection::{Connection, Credential, CredentialSource, Host, Secret};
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
use pulls::REPOS;
use wire::User;

const TOKEN_FIELD: &str = "token";
const GH: &str = "gh";
const GH_TOKEN_ARGS: [&str; 3] = ["auth", "token", "--hostname"];
const GH_PROMPT_VAR: &str = "GH_PROMPT_DISABLED";
const GH_PROMPT_OFF: &str = "1";
const GH_TIMEOUT: Duration = Duration::from_secs(10);
const USER: &str = "user";
const NO_GH: &str = "The gh command is not installed on the machine running the server";
const NUMBER_SIGIL: &str = "#";
const MENTION_SIGIL: &str = "@";
const NUMBERED: &[ReferenceKind] = &[ReferenceKind::Issue, ReferenceKind::ChangeRequest];
const NUMBER_URL: &str = "https://{host}/{repo}/issues/{number}";

static DESCRIPTOR: Descriptor = Descriptor {
    id: "github",
    name: "GitHub",
    default_host: Some("github.com"),
    fixed_host: None,
    host_label: "Host",
    host_placeholder: "github.com",
    sources: &[CredentialSource::Token, CredentialSource::Cli],
    fields: &[CredentialField {
        id: TOKEN_FIELD,
        label: "Personal access token",
        secret: true,
        placeholder: "ghp_...",
    }],
    token_url: Some("https://github.com/settings/tokens"),
    cli_name: Some("gh"),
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
        change_request_noun: Some("pull request"),
        change_request_short_noun: Some("PR"),
        change_request_sigil: Some(NUMBER_SIGIL),
        reactions: true,
        edit_comments: true,
        delete_comments: true,
        edit_change_requests: true,
        reviewers: true,
        labels: true,
        viewed_files: ViewedFilesMode::Host,
        update_methods: &[UpdateMethod::Merge, UpdateMethod::Rebase],
        auto_merge: true,
        delete_branch: true,
        revert: true,
        approve_workflows: true,
        mentions: true,
        media: true,
        reference_sigils: &[ReferenceSigil {
            sigil: NUMBER_SIGIL,
            kinds: NUMBERED,
        }],
        autolinks: &[
            Autolink {
                form: AutolinkForm::Number,
                sigil: Some(NUMBER_SIGIL),
                kinds: NUMBERED,
                url: NUMBER_URL,
            },
            Autolink {
                form: AutolinkForm::RepoNumber,
                sigil: Some(NUMBER_SIGIL),
                kinds: NUMBERED,
                url: NUMBER_URL,
            },
            Autolink {
                form: AutolinkForm::Commit,
                sigil: None,
                kinds: &[ReferenceKind::Commit],
                url: "https://{host}/{repo}/commit/{sha}",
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
                url: "https://{host}/orgs/{org}/teams/{team}",
            },
        ],
        repositories: true,
        change_request_templates: TemplateLocations {
            files: &[
                ".github/pull_request_template.md",
                ".github/pull_request_template.txt",
                "pull_request_template.md",
                "pull_request_template.txt",
                "docs/pull_request_template.md",
                "docs/pull_request_template.txt",
            ],
            directories: &[
                ".github/PULL_REQUEST_TEMPLATE",
                "PULL_REQUEST_TEMPLATE",
                "docs/PULL_REQUEST_TEMPLATE",
            ],
            preferred: None,
        },
    },
};

pub struct GitHub;

impl Integration for GitHub {
    fn descriptor(&self) -> &'static Descriptor {
        &DESCRIPTOR
    }

    fn authorize(&self, connection: &Connection) -> Result<ApiAccess, IntegrationError> {
        Ok(Api::new(connection)?.access())
    }

    fn probe(&self, connection: &Connection) -> Result<Account, IntegrationError> {
        let user: User = Api::new(connection)?.get(&[USER], &[])?;
        Ok(user.into())
    }

    /// What `gh auth token` prints for `host`. The token is read for each
    /// use and never logged.
    fn cli_credential(&self, host: &Host) -> Result<Credential, IntegrationError> {
        let mut command = Command::new(GH);
        command
            .args(GH_TOKEN_ARGS)
            .arg(host.as_str())
            .env(GH_PROMPT_VAR, GH_PROMPT_OFF);
        let finished =
            bounded_process::run(&mut command, GH_TIMEOUT).map_err(|error| match error {
                ProcessError::Spawn(spawn) if spawn.kind() == ErrorKind::NotFound => {
                    IntegrationError::Unsupported(NO_GH.to_owned())
                }
                other => IntegrationError::Failed(format!(
                    "The gh auth token command did not answer: {other}"
                )),
            })?;
        let token = String::from_utf8(finished.stdout).unwrap_or_default();
        let token = token.trim();
        if !finished.status.success() || token.is_empty() {
            return Err(IntegrationError::Unauthorized(format!(
                "The gh command is not signed in to {host}, so run gh auth login --hostname {host}"
            )));
        }
        Ok(Credential::new(
            [(TOKEN_FIELD.to_owned(), Secret::new(token.to_owned()))].into(),
        ))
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

    fn branches(&self) -> Option<&dyn ChangeRequestBranches> {
        Some(self)
    }

    fn editing(&self) -> Option<&dyn ChangeRequestEditing> {
        Some(self)
    }

    fn triage(&self) -> Option<&dyn ChangeRequestTriage> {
        Some(self)
    }

    fn viewed_files(&self) -> Option<&dyn ViewedFiles> {
        Some(self)
    }

    fn repositories(&self) -> Option<&dyn Repositories> {
        Some(self)
    }

    fn references(&self) -> Option<&dyn References> {
        Some(self)
    }

    fn repository_of(&self, path: &[&str]) -> Option<String> {
        let [REPOS, owner, name, ..] = path else {
            return None;
        };
        Some(format!("{owner}/{name}"))
    }

    fn media(&self) -> Option<&dyn Media> {
        Some(self)
    }
}
