//! Named provider credentials: their names, credential files, the selection the
//! user made per provider, and the quota health every Caudra process shares.

mod active;
pub(crate) mod health;
mod migrate;
mod store;

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::auth::{MAX_NAME_BYTES, NameError, validate_name};

pub(crate) use active::ACTIVE as ACTIVE_CREDENTIAL_SELECTIONS;
pub use active::{
    CredentialSelection, SavedSelection, persist_credential_selection, persist_saved_selection,
    read_credential_selection, read_credential_selections, read_saved_selection,
    try_read_credential_selections,
};
pub use health::{
    StoredCredentialHealth, StoredQuotaWindow, delete_credential_health, load_credential_health,
    rename_credential_health, save_credential_health,
};
pub use migrate::{ensure_legacy_auth_migrated, migrate_legacy_auth};
pub use store::{
    StoredCredential, StoredSecret, delete_credential, list_credential_providers, list_credentials,
    load_credential, lock_credential, lock_credential_edits, rename_credential, save_credential,
    save_credential_tokens_locked, try_lock_credential, write_credential_locked,
};

/// The selection value that means "let the switching policy choose", so no
/// credential may take it as a name.
pub const AUTO_SELECTION: &str = "auto";
/// What a credential migrated from the single-credential layout is called.
pub const DEFAULT_CREDENTIAL: &str = "default";
pub const MAX_PROVIDER_SLUG_BYTES: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CredentialNameError {
    #[error(transparent)]
    Invalid(#[from] NameError),
    #[error("`{AUTO_SELECTION}` is reserved for automatic switching")]
    Reserved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ProviderSlugError {
    #[error("provider slug must not be empty")]
    Empty,
    #[error("provider slug exceeds {MAX_PROVIDER_SLUG_BYTES} bytes")]
    TooLong,
    #[error("provider slug may contain only ASCII letters, digits, '-', '_', and inner '.'")]
    InvalidCharacter,
}

/// A provider slug is a directory name under `auth/credentials`, so it must not
/// traverse or hide.
pub fn validate_provider_slug(slug: &str) -> Result<(), ProviderSlugError> {
    let first = slug.bytes().next().ok_or(ProviderSlugError::Empty)?;
    if slug.len() > MAX_PROVIDER_SLUG_BYTES {
        return Err(ProviderSlugError::TooLong);
    }
    if first == b'.'
        || slug.contains("..")
        || !slug
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(ProviderSlugError::InvalidCharacter);
    }
    Ok(())
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct CredentialName(String);

impl CredentialName {
    pub fn new(name: impl Into<String>) -> Result<Self, CredentialNameError> {
        let name = name.into();
        validate_name(&name)?;
        if name == AUTO_SELECTION {
            return Err(CredentialNameError::Reserved);
        }
        Ok(Self(name))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for CredentialName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_tuple("CredentialName")
            .field(&self.0)
            .finish()
    }
}

impl fmt::Display for CredentialName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for CredentialName {
    type Err = CredentialNameError;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        Self::new(name)
    }
}

impl TryFrom<String> for CredentialName {
    type Error = CredentialNameError;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        Self::new(name)
    }
}

impl From<CredentialName> for String {
    fn from(name: CredentialName) -> Self {
        name.0
    }
}

/// Who a credential signs in as, read at login. It tells a second login as the
/// same person from a new credential, names the credential, and labels it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountIdentity {
    /// The provider's stable id for the account or organization.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organization: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
}

impl AccountIdentity {
    /// Whether both sides name the same provider account. Identities with nothing to
    /// compare never match.
    pub fn same_as(&self, other: &Self) -> bool {
        match (&self.subject, &other.subject) {
            (Some(left), Some(right)) => left == right,
            _ => self.email.is_some() && self.email == other.email,
        }
    }

    /// A valid credential name drawn from the email's local part or the
    /// organization, for login to offer.
    pub fn suggested_name(&self) -> Option<CredentialName> {
        let local_part = self
            .email
            .as_deref()
            .and_then(|email| email.split('@').next());
        [local_part, self.organization.as_deref()]
            .into_iter()
            .flatten()
            .find_map(|raw| CredentialName::new(slugify(raw)).ok())
    }
}

fn slugify(raw: &str) -> String {
    let mut slug = String::with_capacity(raw.len());
    for character in raw.chars().flat_map(char::to_lowercase) {
        if character.is_ascii_alphanumeric() {
            slug.push(character);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let trimmed = slug.trim_end_matches('-');
    trimmed[..trimmed.len().min(MAX_NAME_BYTES)]
        .trim_end_matches('-')
        .to_owned()
}

/// One credential of one provider, shown as `provider:name`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CredentialId {
    pub provider: String,
    pub name: CredentialName,
}

impl CredentialId {
    pub fn new(provider: impl Into<String>, name: CredentialName) -> Self {
        Self {
            provider: provider.into(),
            name,
        }
    }
}

impl fmt::Display for CredentialId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}:{}", self.provider, self.name)
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    #[test_case("personal" ; "plain")]
    #[test_case("env-2" ; "numbered")]
    #[test_case("work_team" ; "underscore")]
    fn credential_names_accept_slugs(name: &str) {
        assert_eq!(CredentialName::new(name).unwrap().as_str(), name);
    }

    #[test_case("", CredentialNameError::Invalid(NameError::Empty) ; "empty")]
    #[test_case("auto", CredentialNameError::Reserved ; "reserved")]
    #[test_case("Team", CredentialNameError::Invalid(NameError::InvalidStart) ; "uppercase")]
    #[test_case("a/b", CredentialNameError::Invalid(NameError::InvalidCharacter) ; "separator")]
    fn credential_names_are_validated(name: &str, expected: CredentialNameError) {
        assert_eq!(CredentialName::new(name), Err(expected));
    }

    #[test_case("anthropic" ; "builtin")]
    #[test_case("ninfer-4090" ; "custom")]
    #[test_case("fireworks.ai" ; "dotted")]
    fn provider_slugs_accept_directory_names(slug: &str) {
        assert_eq!(validate_provider_slug(slug), Ok(()));
    }

    #[test_case("", ProviderSlugError::Empty ; "empty")]
    #[test_case("..", ProviderSlugError::InvalidCharacter ; "parent")]
    #[test_case(".hidden", ProviderSlugError::InvalidCharacter ; "hidden")]
    #[test_case("a/b", ProviderSlugError::InvalidCharacter ; "separator")]
    fn provider_slugs_are_validated(slug: &str, expected: ProviderSlugError) {
        assert_eq!(validate_provider_slug(slug), Err(expected));
    }

    #[test_case(Some("Jane.Doe@example.com"), None, Some("jane-doe") ; "email_local_part")]
    #[test_case(None, Some("Acme Corp"), Some("acme-corp") ; "organization")]
    #[test_case(Some("auto@example.com"), None, None ; "reserved_local_part")]
    #[test_case(None, None, None ; "nothing")]
    fn identities_suggest_names(
        email: Option<&str>,
        organization: Option<&str>,
        expected: Option<&str>,
    ) {
        let identity = AccountIdentity {
            email: email.map(str::to_owned),
            organization: organization.map(str::to_owned),
            ..AccountIdentity::default()
        };
        assert_eq!(
            identity
                .suggested_name()
                .as_ref()
                .map(CredentialName::as_str),
            expected
        );
    }

    #[test_case(Some("u1"), None, Some("u1"), None, true ; "same_subject")]
    #[test_case(Some("u1"), Some("a@x"), Some("u2"), Some("a@x"), false ; "subject_wins")]
    #[test_case(None, Some("a@x"), None, Some("a@x"), true ; "same_email")]
    #[test_case(None, None, None, None, false ; "nothing_to_compare")]
    fn identities_compare_subject_then_email(
        left_subject: Option<&str>,
        left_email: Option<&str>,
        right_subject: Option<&str>,
        right_email: Option<&str>,
        expected: bool,
    ) {
        let identity = |subject: Option<&str>, email: Option<&str>| AccountIdentity {
            subject: subject.map(str::to_owned),
            email: email.map(str::to_owned),
            ..AccountIdentity::default()
        };
        assert_eq!(
            identity(left_subject, left_email).same_as(&identity(right_subject, right_email)),
            expected
        );
    }

    #[test]
    fn credential_ids_display_provider_and_name() {
        let id = CredentialId::new("anthropic", CredentialName::new("team").unwrap());
        assert_eq!(id.to_string(), "anthropic:team");
    }
}
