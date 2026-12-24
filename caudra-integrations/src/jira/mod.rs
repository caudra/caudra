//! Jira Cloud: the only code that knows Jira. It signs in with an account's
//! email and API token, finds issues with JQL, and turns the Atlassian
//! Document Format Jira keeps rich text in into markdown.

mod adf;
mod api;
mod issues;
mod jql;
#[cfg(test)]
mod tests;
mod wire;

use crate::IntegrationError;
use crate::connection::{Connection, CredentialSource};
use crate::integration::{
    ApiAccess, Capabilities, CredentialField, Descriptor, Integration, TemplateLocations,
    ViewedFilesMode,
};
use crate::issues::{IssueTracker, repository_of};
use crate::model::Account;
use api::Api;
use issues::ISSUE;
use jql::issue_key;
use wire::JiraUser;

const EMAIL_FIELD: &str = "email";
const TOKEN_FIELD: &str = "token";
const MYSELF: &str = "myself";

static DESCRIPTOR: Descriptor = Descriptor {
    id: "jira",
    name: "Jira",
    default_host: None,
    fixed_host: None,
    host_label: "Site",
    host_placeholder: "your-team.atlassian.net",
    sources: &[CredentialSource::Token],
    fields: &[
        CredentialField {
            id: EMAIL_FIELD,
            label: "Email",
            secret: false,
            placeholder: "you@example.com",
        },
        CredentialField {
            id: TOKEN_FIELD,
            label: "API token",
            secret: true,
            placeholder: "",
        },
    ],
    token_url: Some("https://id.atlassian.com/manage-profile/security/api-tokens"),
    cli_name: None,
    capabilities: Capabilities {
        change_requests: false,
        review: false,
        issues: true,
        issues_need_repository: false,
        merge_methods: &[],
        resolve_threads: false,
        comment_ranges: false,
        drafts: false,
        create_change_requests: false,
        change_request_noun: None,
        change_request_short_noun: None,
        change_request_sigil: None,
        reactions: false,
        edit_comments: false,
        delete_comments: false,
        edit_change_requests: false,
        reviewers: false,
        labels: false,
        viewed_files: ViewedFilesMode::None,
        update_methods: &[],
        auto_merge: false,
        delete_branch: false,
        revert: false,
        approve_workflows: false,
        mentions: false,
        media: false,
        reference_sigils: &[],
        autolinks: &[],
        repositories: false,
        change_request_templates: TemplateLocations {
            files: &[],
            directories: &[],
            preferred: None,
        },
    },
};

pub struct Jira;

impl Integration for Jira {
    fn descriptor(&self) -> &'static Descriptor {
        &DESCRIPTOR
    }

    fn authorize(&self, connection: &Connection) -> Result<ApiAccess, IntegrationError> {
        Ok(Api::new(connection)?.access())
    }

    fn probe(&self, connection: &Connection) -> Result<Account, IntegrationError> {
        let myself: JiraUser = Api::new(connection)?.get(&[MYSELF], &[])?;
        Ok(myself.into())
    }

    fn issues(&self) -> Option<&dyn IssueTracker> {
        Some(self)
    }

    fn repository_of(&self, path: &[&str]) -> Option<String> {
        let [ISSUE, key, ..] = path else {
            return None;
        };
        issue_key(key).map(|key| repository_of(&key).to_owned())
    }
}
