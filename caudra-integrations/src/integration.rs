//! What every integration offers: a description the settings form is drawn
//! from, a probe that checks a credential, and the capabilities it has.

use serde::Serialize;

use crate::IntegrationError;
use crate::change_requests::{ChangeRequestReview, ChangeRequests};
use crate::connection::{Connection, Credential, CredentialSource, Host};
use crate::issues::IssueTracker;
use crate::model::{Account, MergeMethod};

const NO_CLI: &str = "This service has no command-line login to use";

/// One field the settings form asks for when the source is a token.
#[derive(Debug, Serialize)]
pub struct CredentialField {
    pub id: &'static str,
    pub label: &'static str,
    pub secret: bool,
    pub placeholder: &'static str,
}

/// What an integration can do, so the web UI shows only what works.
#[derive(Debug, Serialize)]
pub struct Capabilities {
    pub change_requests: bool,
    pub review: bool,
    pub issues: bool,
    pub merge_methods: &'static [MergeMethod],
    pub resolve_threads: bool,
    pub drafts: bool,
    /// Whether a change request can be opened from the web UI.
    pub create_change_requests: bool,
    /// What the service calls a change request, such as "pull request".
    pub change_request_noun: Option<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct Descriptor {
    pub id: &'static str,
    pub name: &'static str,
    /// `None` when the user must name the host, as for a self-hosted service.
    pub default_host: Option<&'static str>,
    pub host_label: &'static str,
    pub host_placeholder: &'static str,
    pub sources: &'static [CredentialSource],
    pub fields: &'static [CredentialField],
    /// Where to create a token, for a help link.
    pub token_url: Option<&'static str>,
    pub capabilities: Capabilities,
}

/// A service. Every call is blocking: callers run them off their async
/// runtime's threads.
pub trait Integration: Send + Sync {
    fn descriptor(&self) -> &'static Descriptor;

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
}
