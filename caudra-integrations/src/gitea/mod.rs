//! Gitea, Forgejo and Codeberg: the only code that knows them. Both products
//! answer the same REST API under `/api/v1`. [`Flavor`] tells their
//! differences apart, and the server's version decides which routes exist.

mod api;
mod branches;
mod collaboration;
mod discovery;
mod issues;
mod pulls;
mod review;
mod search;
#[cfg(test)]
mod tests;
mod version;
mod wire;

use crate::IntegrationError;
use crate::change_requests::{
    ChangeRequestBranches, ChangeRequestEditing, ChangeRequestReview, ChangeRequestTriage,
    ChangeRequests,
};
use crate::connection::{Connection, CredentialSource, RequestPolicy};
use crate::integration::{
    ApiAccess, Autolink, AutolinkForm, Capabilities, CredentialField, Descriptor, Integration,
    ReferenceSigil, TemplateLocations, ViewedFilesMode,
};
use crate::issues::IssueTracker;
use crate::media::Media;
use crate::model::{Account, MergeMethod, ReferenceKind, UpdateMethod};
use crate::references::References;
use crate::repositories::Repositories;
use api::{Api, REPOS};
use issues::SEARCH;
use pulls::ISSUES;

const TOKEN_FIELD: &str = "token";
const NUMBER_SIGIL: &str = "#";
const MENTION_SIGIL: &str = "@";
const NUMBERED: &[ReferenceKind] = &[ReferenceKind::Issue, ReferenceKind::ChangeRequest];
const NUMBER_URL: &str = "https://{host}/{repo}/issues/{number}";
const CODEBERG_HOST: &str = "codeberg.org";

const CAPABILITIES: Capabilities = Capabilities {
    change_requests: true,
    review: true,
    issues: true,
    issues_need_repository: false,
    merge_methods: &[MergeMethod::Merge, MergeMethod::Rebase, MergeMethod::Squash],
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
    viewed_files: ViewedFilesMode::Server,
    update_methods: &[UpdateMethod::Merge, UpdateMethod::Rebase],
    auto_merge: true,
    delete_branch: true,
    revert: false,
    approve_workflows: false,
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
            url: "https://{host}/org/{org}/teams/{team}",
        },
    ],
    repositories: true,
    change_request_templates: FORGEJO_TEMPLATES,
};

const GITEA_TEMPLATES: TemplateLocations = TemplateLocations {
    files: &[
        "pull_request_template.md",
        ".gitea/pull_request_template.md",
        ".github/pull_request_template.md",
    ],
    directories: &[],
    preferred: None,
};

const FORGEJO_TEMPLATES: TemplateLocations = TemplateLocations {
    files: &[
        ".forgejo/pull_request_template.md",
        ".gitea/pull_request_template.md",
        ".github/pull_request_template.md",
        "docs/pull_request_template.md",
    ],
    directories: &[],
    preferred: None,
};

const BASE: Descriptor = Descriptor {
    id: "forgejo",
    name: "Forgejo",
    default_host: None,
    fixed_host: None,
    host_label: "Host",
    host_placeholder: "git.example.com",
    sources: &[CredentialSource::Token],
    fields: &[CredentialField {
        id: TOKEN_FIELD,
        label: "Access token with read and write repository, issue and user scopes, and read organization",
        secret: true,
        placeholder: "",
    }],
    token_url: Some("https://{host}/user/settings/applications"),
    cli_name: None,
    capabilities: CAPABILITIES,
};

pub static GITEA: Descriptor = Descriptor {
    id: "gitea",
    name: "Gitea",
    capabilities: Capabilities {
        comment_ranges: false,
        approve_workflows: true,
        change_request_templates: GITEA_TEMPLATES,
        ..CAPABILITIES
    },
    ..BASE
};

pub static FORGEJO: Descriptor = BASE;

pub static CODEBERG: Descriptor = Descriptor {
    id: "codeberg",
    name: "Codeberg",
    default_host: Some(CODEBERG_HOST),
    fixed_host: Some(CODEBERG_HOST),
    host_placeholder: CODEBERG_HOST,
    ..BASE
};

/// Which product a server runs. Forgejo forked from Gitea, so both share
/// most of the API and differ in a few routes and fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flavor {
    Gitea,
    Forgejo,
}

/// One Gitea-family service: its descriptor, the product it expects, and how
/// its connections send.
pub struct Forge {
    descriptor: &'static Descriptor,
    flavor: Flavor,
    policy: RequestPolicy,
}

impl Forge {
    pub const fn new(
        descriptor: &'static Descriptor,
        flavor: Flavor,
        policy: RequestPolicy,
    ) -> Self {
        Self {
            descriptor,
            flavor,
            policy,
        }
    }
}

impl Integration for Forge {
    fn descriptor(&self) -> &'static Descriptor {
        self.descriptor
    }

    fn request_policy(&self) -> RequestPolicy {
        self.policy.clone()
    }

    fn authorize(&self, connection: &Connection) -> Result<ApiAccess, IntegrationError> {
        Ok(Api::new(connection)?.access())
    }

    /// Checks the server runs this service's product before it reads the
    /// account, and keeps the version for the routes it gates.
    fn probe(&self, connection: &Connection) -> Result<Account, IntegrationError> {
        let api = Api::new(connection)?;
        let server = version::detect(&api)?;
        if server.flavor != self.flavor {
            return Err(IntegrationError::Invalid(
                version::runs(server.flavor).to_owned(),
            ));
        }
        let account = api.viewer()?.into();
        version::remember(connection, server);
        Ok(account)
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

    fn repository_of(&self, path: &[&str]) -> Option<String> {
        match path {
            [REPOS, ISSUES, SEARCH, ..] => None,
            [REPOS, owner, name, ..] => Some(format!("{owner}/{name}")),
            _ => None,
        }
    }

    fn media(&self) -> Option<&dyn Media> {
        Some(self)
    }
}
