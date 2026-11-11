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
use crate::integration::{Capabilities, CredentialField, Descriptor, Integration};
use crate::issues::IssueTracker;
use crate::model::Account;
use api::Api;
use wire::JiraUser;

const EMAIL_FIELD: &str = "email";
const TOKEN_FIELD: &str = "token";
const MYSELF: &str = "myself";

static DESCRIPTOR: Descriptor = Descriptor {
    id: "jira",
    name: "Jira",
    default_host: None,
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
    capabilities: Capabilities {
        change_requests: false,
        review: false,
        issues: true,
        merge_methods: &[],
        resolve_threads: false,
        drafts: false,
        create_change_requests: false,
        change_request_noun: None,
    },
};

pub struct Jira;

impl Integration for Jira {
    fn descriptor(&self) -> &'static Descriptor {
        &DESCRIPTOR
    }

    fn probe(&self, connection: &Connection) -> Result<Account, IntegrationError> {
        let myself: JiraUser = Api::new(connection)?.get(&[MYSELF], &[])?;
        Ok(myself.into())
    }

    fn issues(&self) -> Option<&dyn IssueTracker> {
        Some(self)
    }
}
