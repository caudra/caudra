//! What a sign-in brings back, and which stored provider account it lands in: the one
//! it names, the one it signs in as again, or a new one named after it.

use std::fmt;

use caudra_storage::auth::now_millis;
use caudra_storage::provider_accounts::{
    AccountIdentity, DEFAULT_PROVIDER_ACCOUNT, ProviderAccountId, ProviderAccountName,
    StoredProviderAccount, StoredSecret, list_provider_accounts, load_provider_account,
    lock_provider_account_edits, save_provider_account,
};
use caudra_storage::{StateDir, StorageError};

use super::registry::invalidate;
use crate::AgentError;

const NUMBERED_PROVIDER_ACCOUNT_PREFIX: &str = "account";
const FIRST_NUMBERED_PROVIDER_ACCOUNT: usize = 2;
const OAUTH_KIND: &str = "oauth";
const API_KEY_KIND: &str = "api_key";

/// A credential a login produced, not yet stored. Its `Debug` shows only the kind of secret,
/// never the secret or who it signs in as.
#[derive(Clone, PartialEq, Eq)]
pub struct LoginCredential {
    pub secret: StoredSecret,
    pub identity: AccountIdentity,
}

impl fmt::Debug for LoginCredential {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self.secret {
            StoredSecret::OAuth(_) => OAUTH_KIND,
            StoredSecret::ApiKey(_) => API_KEY_KIND,
        };
        formatter
            .debug_struct("LoginCredential")
            .field("kind", &kind)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedLogin {
    pub id: ProviderAccountId,
    /// The login replaced the credential of a provider account that already existed.
    pub refreshed: bool,
}

/// Why [`renew_login`] saved nothing.
#[derive(Debug, thiserror::Error)]
pub enum RenewLoginError {
    #[error("the provider account {0} is no longer stored")]
    NotStored(ProviderAccountId),
    #[error("the login signs in as someone other than the provider account {0}")]
    OtherAccount(ProviderAccountId),
    #[error(transparent)]
    Storage(#[from] StorageError),
}

/// Where a login without a name lands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginTarget {
    /// The stored provider account it signs in as again.
    Existing(ProviderAccountName),
    /// A new provider account, under the name [`save_login`] would give it.
    New(ProviderAccountName),
}

/// Where [`save_login`] puts `login` when it is given no name, so a caller
/// can offer the name before it is used.
pub fn login_target(
    dir: &StateDir,
    provider: &str,
    login: &LoginCredential,
) -> Result<LoginTarget, AgentError> {
    let existing = list_provider_accounts(dir, provider)?;
    Ok(match signed_in_as(&existing, login) {
        Some((name, _)) => LoginTarget::Existing(name.clone()),
        None => LoginTarget::New(free_name(&existing, &login.identity)?),
    })
}

/// Stores `login` as `name`, or else in the provider account it signs in as again, or
/// else in a new provider account named by [`suggest_provider_account_name`].
/// Holds [`lock_provider_account_edits`] so a rename never finds its new name
/// free and then loses it to a login.
pub fn save_login(
    dir: &StateDir,
    provider: &str,
    login: LoginCredential,
    name: Option<&ProviderAccountName>,
) -> Result<SavedLogin, AgentError> {
    let _edits = lock_provider_account_edits(dir)?;
    let (name, previous) = match name {
        Some(name) => (
            name.clone(),
            load_provider_account(dir, &ProviderAccountId::new(provider, name.clone()))?,
        ),
        None => {
            let existing = list_provider_accounts(dir, provider)?;
            match signed_in_as(&existing, &login) {
                Some((name, provider_account)) => (name.clone(), Some(provider_account.clone())),
                None => (free_name(&existing, &login.identity)?, None),
            }
        }
    };
    let id = ProviderAccountId::new(provider, name);
    let refreshed = previous.is_some();
    store_login(dir, &id, login, previous)?;
    Ok(SavedLogin { id, refreshed })
}

/// Stores `login` as the provider account `id` it signs in to again, which
/// must still be stored, so a rename or a delete during the login never brings
/// it back. A login known to be someone else's is refused.
pub fn renew_login(
    dir: &StateDir,
    id: &ProviderAccountId,
    login: LoginCredential,
) -> Result<(), RenewLoginError> {
    let _edits = lock_provider_account_edits(dir)?;
    let previous =
        load_provider_account(dir, id)?.ok_or_else(|| RenewLoginError::NotStored(id.clone()))?;
    if previous.identity.differs_from(&login.identity) {
        return Err(RenewLoginError::OtherAccount(id.clone()));
    }
    store_login(dir, id, login, Some(previous))?;
    Ok(())
}

/// Saves `login` over `previous`, whose identity stays while the login has none.
fn store_login(
    dir: &StateDir,
    id: &ProviderAccountId,
    login: LoginCredential,
    previous: Option<StoredProviderAccount>,
) -> Result<(), StorageError> {
    let (created_at, identity) = match previous {
        Some(previous) if login.identity == AccountIdentity::default() => {
            (previous.created_at, previous.identity)
        }
        Some(previous) => (previous.created_at, login.identity),
        None => (now_millis(), login.identity),
    };
    save_provider_account(
        dir,
        id,
        &StoredProviderAccount {
            secret: login.secret,
            identity,
            created_at,
        },
    )?;
    invalidate(Some(&id.provider));
    Ok(())
}

/// The name [`save_login`] gives a new provider account signing in as `identity`.
pub fn suggest_provider_account_name(
    dir: &StateDir,
    provider: &str,
    identity: &AccountIdentity,
) -> Result<ProviderAccountName, AgentError> {
    free_name(&list_provider_accounts(dir, provider)?, identity)
}

fn signed_in_as<'a>(
    existing: &'a [(ProviderAccountName, StoredProviderAccount)],
    login: &LoginCredential,
) -> Option<&'a (ProviderAccountName, StoredProviderAccount)> {
    existing
        .iter()
        .find(|(_, provider_account)| signs_in_as(provider_account, login))
}

fn signs_in_as(provider_account: &StoredProviderAccount, login: &LoginCredential) -> bool {
    match (&provider_account.secret, &login.secret) {
        (StoredSecret::ApiKey(stored), StoredSecret::ApiKey(new))
            if stored.api_key == new.api_key =>
        {
            true
        }
        _ => provider_account.identity.same_as(&login.identity),
    }
}

fn free_name(
    existing: &[(ProviderAccountName, StoredProviderAccount)],
    identity: &AccountIdentity,
) -> Result<ProviderAccountName, AgentError> {
    let taken = |name: &ProviderAccountName| existing.iter().any(|(existing, _)| existing == name);
    if let Some(name) = identity.suggested_name().filter(|name| !taken(name)) {
        return Ok(name);
    }
    if existing.is_empty() {
        return provider_account_name(DEFAULT_PROVIDER_ACCOUNT.to_owned());
    }
    let mut number = FIRST_NUMBERED_PROVIDER_ACCOUNT;
    loop {
        let name = provider_account_name(format!("{NUMBERED_PROVIDER_ACCOUNT_PREFIX}-{number}"))?;
        if !taken(&name) {
            return Ok(name);
        }
        number += 1;
    }
}

fn provider_account_name(name: String) -> Result<ProviderAccountName, AgentError> {
    ProviderAccountName::new(name).map_err(|error| StorageError::from(error).into())
}

#[cfg(test)]
mod tests {
    use caudra_storage::auth::{OAuthTokens, ProviderCredentials};
    use caudra_storage::provider_accounts::save_provider_account;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;

    const PROVIDER: &str = "anthropic";
    const EMAIL: &str = "jane.doe@example.com";
    const SUGGESTED: &str = "jane-doe";
    const OTHER_EMAIL: &str = "sam@example.com";
    const SUBJECT: &str = "user-1";
    const API_KEY: &str = "sk-ant-first";
    const OTHER_API_KEY: &str = "sk-ant-second";
    const ACCESS: &str = "access";
    const NEW_ACCESS: &str = "new-access";
    const CREATED_AT: u64 = 1_767_225_600_000;
    const WORK: &str = "work";
    const SAME_PROVIDER_ACCOUNT: &str =
        "a second login as the same provider account must refresh it in place";
    const KEEPS_CREATION: &str = "a refreshed provider account keeps when it was first added";

    fn state() -> (TempDir, StateDir) {
        let temp = TempDir::new().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        (temp, dir)
    }

    fn name(name: &str) -> ProviderAccountName {
        ProviderAccountName::new(name).unwrap()
    }

    fn work() -> ProviderAccountId {
        ProviderAccountId::new(PROVIDER, name(WORK))
    }

    fn identity(subject: Option<&str>, email: Option<&str>) -> AccountIdentity {
        AccountIdentity {
            subject: subject.map(str::to_owned),
            email: email.map(str::to_owned),
            ..AccountIdentity::default()
        }
    }

    fn oauth(access: &str, identity: AccountIdentity) -> LoginCredential {
        LoginCredential {
            secret: StoredSecret::OAuth(OAuthTokens {
                access: access.into(),
                refresh: access.into(),
                expires: u64::MAX,
                refresh_expires: None,
                account_id: None,
            }),
            identity,
        }
    }

    fn api_key(key: &str) -> LoginCredential {
        LoginCredential {
            secret: StoredSecret::ApiKey(ProviderCredentials {
                api_key: key.into(),
                host: None,
                origin: None,
            }),
            identity: AccountIdentity::default(),
        }
    }

    fn store(dir: &StateDir, provider_account: &str, login: LoginCredential) {
        save_provider_account(
            dir,
            &ProviderAccountId::new(PROVIDER, name(provider_account)),
            &StoredProviderAccount {
                secret: login.secret,
                identity: login.identity,
                created_at: CREATED_AT,
            },
        )
        .unwrap();
    }

    fn stored(dir: &StateDir, provider_account: &str) -> StoredProviderAccount {
        load_provider_account(
            dir,
            &ProviderAccountId::new(PROVIDER, name(provider_account)),
        )
        .unwrap()
        .unwrap()
    }

    #[test_case(Some(EMAIL), &[], SUGGESTED ; "named_after_the_email")]
    #[test_case(None, &[], DEFAULT_PROVIDER_ACCOUNT ; "first_without_identity_is_default")]
    #[test_case(None, &[WORK], "account-2" ; "next_without_identity_is_numbered")]
    #[test_case(Some(EMAIL), &[SUGGESTED], "account-2" ; "suggestion_taken_by_another")]
    #[test_case(None, &[WORK, "account-2"], "account-3" ; "skips_taken_numbers")]
    fn new_logins_get_a_free_name(email: Option<&str>, taken: &[&str], expected: &str) {
        let (_temp, dir) = state();
        for (index, provider_account) in taken.iter().enumerate() {
            store(
                &dir,
                provider_account,
                oauth(ACCESS, identity(Some(&index.to_string()), None)),
            );
        }
        let login = oauth(NEW_ACCESS, identity(Some(SUBJECT), email));

        assert_eq!(
            suggest_provider_account_name(&dir, PROVIDER, &login.identity).unwrap(),
            name(expected)
        );
        let saved = save_login(&dir, PROVIDER, login, None).unwrap();

        assert_eq!(saved.id, ProviderAccountId::new(PROVIDER, name(expected)));
        assert!(!saved.refreshed);
    }

    #[test_case(identity(Some(SUBJECT), None), identity(Some(SUBJECT), Some(OTHER_EMAIL)) ; "same_subject")]
    #[test_case(identity(None, Some(EMAIL)), identity(None, Some(EMAIL)) ; "same_email")]
    fn logins_as_the_same_provider_account_refresh_it(
        first: AccountIdentity,
        second: AccountIdentity,
    ) {
        let (_temp, dir) = state();
        store(&dir, WORK, oauth(ACCESS, first));

        let saved = save_login(&dir, PROVIDER, oauth(NEW_ACCESS, second.clone()), None).unwrap();

        assert_eq!(
            saved.id,
            ProviderAccountId::new(PROVIDER, name(WORK)),
            "{SAME_PROVIDER_ACCOUNT}"
        );
        assert!(saved.refreshed, "{SAME_PROVIDER_ACCOUNT}");
        let provider_account = stored(&dir, WORK);
        assert_eq!(provider_account.identity, second);
        assert_eq!(provider_account.created_at, CREATED_AT, "{KEEPS_CREATION}");
        assert_eq!(provider_account.secret, oauth(NEW_ACCESS, second).secret);
    }

    #[test_case(API_KEY, LoginTarget::Existing(name(WORK)) ; "same_key_targets_its_provider_account")]
    #[test_case(OTHER_API_KEY, LoginTarget::New(name("account-2")) ; "other_key_targets_a_new_one")]
    fn a_login_target_is_where_save_login_puts_it(key: &str, expected: LoginTarget) {
        let (_temp, dir) = state();
        store(&dir, WORK, api_key(API_KEY));

        let target = login_target(&dir, PROVIDER, &api_key(key)).unwrap();
        let saved = save_login(&dir, PROVIDER, api_key(key), None).unwrap();

        assert_eq!(target, expected);
        let (LoginTarget::Existing(name) | LoginTarget::New(name)) = target;
        assert_eq!(saved.id.name, name);
    }

    #[test_case(API_KEY, true ; "same_key_refreshes")]
    #[test_case(OTHER_API_KEY, false ; "other_key_adds")]
    fn api_keys_match_by_value(key: &str, refreshed: bool) {
        let (_temp, dir) = state();
        store(&dir, WORK, api_key(API_KEY));

        let saved = save_login(&dir, PROVIDER, api_key(key), None).unwrap();

        assert_eq!(saved.refreshed, refreshed);
        assert_eq!(saved.id.name == name(WORK), refreshed);
    }

    #[test]
    fn a_named_login_replaces_that_provider_account_and_keeps_its_identity_when_unknown() {
        let (_temp, dir) = state();
        let known = identity(Some(SUBJECT), Some(EMAIL));
        store(&dir, WORK, oauth(ACCESS, known.clone()));

        let saved = save_login(
            &dir,
            PROVIDER,
            oauth(NEW_ACCESS, AccountIdentity::default()),
            Some(&name(WORK)),
        )
        .unwrap();

        assert!(saved.refreshed);
        let provider_account = stored(&dir, WORK);
        assert_eq!(provider_account.identity, known);
        assert_eq!(provider_account.created_at, CREATED_AT, "{KEEPS_CREATION}");
    }

    #[test]
    fn a_named_login_creates_a_missing_provider_account() {
        let (_temp, dir) = state();

        let saved = save_login(&dir, PROVIDER, api_key(API_KEY), Some(&name(WORK))).unwrap();

        assert_eq!(saved.id, ProviderAccountId::new(PROVIDER, name(WORK)));
        assert!(!saved.refreshed);
        assert_eq!(stored(&dir, WORK).secret, api_key(API_KEY).secret);
    }

    #[test_case(AccountIdentity::default(), identity(Some(SUBJECT), Some(EMAIL)) ; "stored_identity_unknown")]
    #[test_case(identity(Some(SUBJECT), Some(EMAIL)), AccountIdentity::default() ; "new_identity_unknown")]
    #[test_case(identity(Some(SUBJECT), None), identity(Some(SUBJECT), None) ; "same_identity")]
    fn a_renewed_login_replaces_only_the_named_provider_account(
        first: AccountIdentity,
        second: AccountIdentity,
    ) {
        let (_temp, dir) = state();
        store(&dir, WORK, oauth(ACCESS, first.clone()));
        let expected = if second == AccountIdentity::default() {
            first
        } else {
            second.clone()
        };

        renew_login(&dir, &work(), oauth(NEW_ACCESS, second.clone())).unwrap();

        assert_eq!(list_provider_accounts(&dir, PROVIDER).unwrap().len(), 1);
        let renewed = stored(&dir, WORK);
        assert_eq!(renewed.secret, oauth(NEW_ACCESS, second).secret);
        assert_eq!(renewed.identity, expected);
        assert_eq!(renewed.created_at, CREATED_AT, "{KEEPS_CREATION}");
    }

    #[test]
    fn a_renewal_as_someone_else_is_refused_and_saves_nothing() {
        let (_temp, dir) = state();
        store(&dir, WORK, oauth(ACCESS, identity(None, Some(EMAIL))));
        let before = stored(&dir, WORK);

        let refused = renew_login(
            &dir,
            &work(),
            oauth(NEW_ACCESS, identity(Some(SUBJECT), Some(OTHER_EMAIL))),
        );

        assert!(matches!(refused, Err(RenewLoginError::OtherAccount(id)) if id == work()));
        assert_eq!(stored(&dir, WORK), before);
    }

    #[test]
    fn a_renewal_never_brings_back_a_removed_provider_account() {
        let (_temp, dir) = state();

        let refused = renew_login(
            &dir,
            &work(),
            oauth(NEW_ACCESS, identity(Some(SUBJECT), None)),
        );

        assert!(matches!(refused, Err(RenewLoginError::NotStored(id)) if id == work()));
        assert!(list_provider_accounts(&dir, PROVIDER).unwrap().is_empty());
    }
}
