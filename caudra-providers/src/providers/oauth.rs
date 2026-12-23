use std::thread;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use caudra_storage::StateDir;
use caudra_storage::auth::{OAuthTokens, now_millis};
use caudra_storage::provider_accounts::{
    ProviderAccountId, ProviderAccountName, StoredSecret, load_provider_account,
    save_provider_account_tokens_locked, try_lock_provider_account,
};
use serde_json::Value;
use thiserror::Error;
use tracing::warn;

use crate::AgentError;
use crate::provider_accounts::hub::{Lease, hub_leases};
use crate::provider_accounts::{CredentialSource, ProviderAccountSecret, ResolvedProviderAccount};

const LOCK_POLL_MIN_MS: u64 = 25;
const LOCK_POLL_MAX_MS: u64 = 100;
const LOCK_WAIT_TIMEOUT: Duration = Duration::from_secs(45);
const JWT_PARTS: usize = 3;
const STATUS_UNAUTHORIZED: u16 = 401;
/// The codes that say a refresh token is expired, revoked or spent:
/// RFC 6749, section 5.2, then the ones OpenAI's Codex client checks for.
const ENDED_LOGIN_CODES: [&str; 4] = [
    "invalid_grant",
    "refresh_token_expired",
    "refresh_token_reused",
    "refresh_token_invalidated",
];

#[derive(Clone, Copy)]
pub(crate) enum RefreshReason<'a> {
    Proactive,
    Rejected(&'a [String]),
}

impl<'a> RefreshReason<'a> {
    /// A refresh with nothing rejected yet only renews a token near expiry.
    pub(crate) fn for_rejected(rejected: &'a [String]) -> Self {
        if rejected.is_empty() {
            Self::Proactive
        } else {
            Self::Rejected(rejected)
        }
    }
}

/// Why a token endpoint gave no tokens.
#[derive(Debug, Error)]
pub(crate) enum TokenError {
    /// The refresh token or code is expired, revoked or spent, so sending it
    /// again never helps.
    #[error(transparent)]
    InvalidGrant(AgentError),
    #[error(transparent)]
    Other(#[from] AgentError),
}

impl TokenError {
    /// The endpoint answered `status` with `body`, which `message` reports.
    pub(crate) fn refused(status: u16, body: &str, message: String) -> Self {
        if oauth_error_codes(body)
            .iter()
            .any(|code| ENDED_LOGIN_CODES.contains(&code.as_str()))
        {
            Self::InvalidGrant(AgentError::api(STATUS_UNAUTHORIZED, message))
        } else {
            Self::Other(AgentError::api(status, message))
        }
    }
}

impl From<TokenError> for AgentError {
    fn from(error: TokenError) -> Self {
        match error {
            TokenError::InvalidGrant(error) | TokenError::Other(error) => error,
        }
    }
}

/// Every place a token endpoint puts its error code. A body may fill several,
/// such as a general `error.type` beside the `error.code` that says why.
fn oauth_error_codes(body: &str) -> Vec<String> {
    let Ok(parsed) = serde_json::from_str::<Value>(body) else {
        return Vec::new();
    };
    ["/error", "/error/code", "/error/type", "/code"]
        .into_iter()
        .filter_map(|place| parsed.pointer(place)?.as_str().map(str::to_owned))
        .collect()
}

/// Where a provider account's secret lives, so the provider signing in as it
/// can refresh its tokens and re-read what a later login replaced: the
/// provider account store on this machine, or the hub that lends it.
#[derive(Clone)]
pub(crate) enum ProviderAccountStore {
    Local {
        storage: StateDir,
        id: ProviderAccountId,
    },
    Hub {
        hub: String,
        provider: String,
        provider_account: ProviderAccountName,
    },
}

impl ProviderAccountStore {
    pub(crate) fn new(storage: StateDir, id: ProviderAccountId) -> Self {
        Self::Local { storage, id }
    }

    /// `None` for a credential from the environment or `providers.toml`,
    /// which Caudra can neither refresh nor re-read.
    pub(crate) fn for_provider_account(
        provider_account: &ResolvedProviderAccount,
    ) -> Result<Option<Self>, AgentError> {
        match &provider_account.source {
            CredentialSource::Stored => Ok(Some(Self::new(
                StateDir::resolve()?,
                provider_account.id.clone(),
            ))),
            CredentialSource::StoredAt(store) => {
                Ok(Some(Self::new(store.clone(), provider_account.id.clone())))
            }
            CredentialSource::Hub {
                hub,
                provider_account: lent,
            } => Ok(Some(Self::Hub {
                hub: hub.clone(),
                provider: provider_account.id.provider.clone(),
                provider_account: lent.clone(),
            })),
            CredentialSource::Env(_) | CredentialSource::Config => Ok(None),
        }
    }

    /// A fresh token. A hub provider account's comes from the hub, which alone
    /// refreshes it: the lease held unless it is near expiry or the token
    /// the provider refused, and otherwise a new one.
    pub(crate) fn refresh(
        &self,
        reason: RefreshReason<'_>,
        refresh: impl Fn(&OAuthTokens) -> Result<OAuthTokens, TokenError>,
    ) -> Result<OAuthTokens, AgentError> {
        match self {
            Self::Local { storage, id } => refresh_from_storage(storage, id, reason, refresh),
            Self::Hub {
                hub,
                provider,
                provider_account,
            } => {
                let lender = hub_leases().ok_or_else(|| hub_unreachable(hub))?;
                if let Some(Lease::Access(held)) = lender.held(hub, provider, provider_account)
                    && usable_without_refresh(&held, reason)
                {
                    return Ok(held);
                }
                let rejected = match reason {
                    RefreshReason::Proactive => None,
                    RefreshReason::Rejected(rejected) => rejected.last().map(String::as_str),
                };
                match lender.lease(hub, provider, provider_account, rejected)? {
                    Lease::Access(tokens) => Ok(tokens),
                    Lease::ApiKey { .. } => Err(AgentError::api(
                        401,
                        format!("hub {hub} lent a key for {provider} account {provider_account}"),
                    )),
                }
            }
        }
    }

    pub(crate) fn reload(&self) -> Result<ProviderAccountSecret, AgentError> {
        match self {
            Self::Local { storage, id } => load_provider_account(storage, id)?
                .map(|provider_account| provider_account.secret.into())
                .ok_or_else(|| AgentError::Config {
                    message: format!(
                        "{id} is signed out; run `caudra auth login {}`",
                        id.provider
                    ),
                }),
            Self::Hub {
                hub,
                provider,
                provider_account,
            } => {
                let lender = hub_leases().ok_or_else(|| hub_unreachable(hub))?;
                match lender.held(hub, provider, provider_account) {
                    Some(lease) => Ok(lease.into()),
                    None => lender
                        .lease(hub, provider, provider_account, None)
                        .map(Into::into),
                }
            }
        }
    }
}

fn hub_unreachable(hub: &str) -> AgentError {
    AgentError::Config {
        message: format!("hub {hub} is unreachable"),
    }
}

pub(crate) fn refresh_from_storage(
    storage: &StateDir,
    provider_account: &ProviderAccountId,
    reason: RefreshReason<'_>,
    refresh: impl Fn(&OAuthTokens) -> Result<OAuthTokens, TokenError>,
) -> Result<OAuthTokens, AgentError> {
    if let Some(tokens) = load_tokens(storage, provider_account)? {
        if usable_without_refresh(&tokens, reason) {
            return Ok(tokens);
        }
        if tokens.refresh_ended() {
            return last_access(provider_account, tokens, reason);
        }
    }

    let started = Instant::now();
    loop {
        let Some(_lock) = try_lock_provider_account(storage, provider_account)? else {
            if started.elapsed() >= LOCK_WAIT_TIMEOUT {
                return Err(AgentError::Config {
                    message: format!(
                        "timed out waiting for another {provider_account} OAuth refresh"
                    ),
                });
            }
            thread::sleep(Duration::from_millis(fastrand::u64(
                LOCK_POLL_MIN_MS..=LOCK_POLL_MAX_MS,
            )));
            if let Some(tokens) = load_tokens(storage, provider_account)?
                && usable_without_refresh(&tokens, reason)
            {
                return Ok(tokens);
            }
            continue;
        };

        let tokens = load_tokens(storage, provider_account)?.ok_or_else(|| {
            AgentError::api(
                401,
                format!("{provider_account} OAuth tokens not found on disk"),
            )
        })?;
        if usable_without_refresh(&tokens, reason) {
            return Ok(tokens);
        }
        if tokens.refresh_ended() {
            return last_access(provider_account, tokens, reason);
        }

        let fresh = match refresh(&tokens) {
            Ok(fresh) => fresh,
            Err(TokenError::InvalidGrant(error)) => {
                warn!(%provider_account, %error, "OAuth login ended; only a new sign-in renews it");
                let ended = ended_now(tokens, reason);
                save_provider_account_tokens_locked(storage, provider_account, &ended)?;
                return last_access(provider_account, ended, reason);
            }
            Err(TokenError::Other(error))
                if matches!(reason, RefreshReason::Proactive)
                    && !tokens.is_hard_expired()
                    && error.is_retryable() =>
            {
                warn!(%provider_account, %error, "OAuth refresh failed; using still-valid access token");
                return Ok(tokens);
            }
            Err(TokenError::Other(error)) => return Err(error),
        };
        if matches!(reason, RefreshReason::Rejected(rejected) if rejected.contains(&fresh.access)) {
            return Err(AgentError::api(
                401,
                format!("{provider_account} OAuth refresh returned the rejected access token"),
            ));
        }
        save_provider_account_tokens_locked(storage, provider_account, &fresh)?;
        return Ok(fresh);
    }
}

/// `tokens` once the provider refused to renew them. An access token it
/// refused as well is over too.
fn ended_now(tokens: OAuthTokens, reason: RefreshReason<'_>) -> OAuthTokens {
    let now = now_millis();
    let refused =
        matches!(reason, RefreshReason::Rejected(rejected) if rejected.contains(&tokens.access));
    OAuthTokens {
        expires: if refused {
            tokens.expires.min(now)
        } else {
            tokens.expires
        },
        refresh_expires: Some(now),
        ..tokens
    }
}

/// What a login that no longer renews still offers: its access token until
/// that expires or is refused.
fn last_access(
    provider_account: &ProviderAccountId,
    tokens: OAuthTokens,
    reason: RefreshReason<'_>,
) -> Result<OAuthTokens, AgentError> {
    if matches!(reason, RefreshReason::Proactive) && !tokens.is_hard_expired() {
        return Ok(tokens);
    }
    let ProviderAccountId { provider, name } = provider_account;
    Err(AgentError::api(
        STATUS_UNAUTHORIZED,
        format!(
            "the login of {provider} account `{name}` ended; sign in again with `caudra auth login {provider} --name {name}`"
        ),
    ))
}

/// The unverified payload of a JWT, for naming the account a login signed in
/// as. Never an authorization decision.
pub(crate) fn jwt_claims(token: &str) -> Option<Value> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != JWT_PARTS {
        return None;
    }
    let payload = URL_SAFE_NO_PAD.decode(parts[1]).ok()?;
    serde_json::from_slice(&payload).ok()
}

#[cfg(test)]
pub(crate) fn unsigned_jwt(claims: &Value) -> String {
    let header = URL_SAFE_NO_PAD.encode(b"{}");
    let payload = URL_SAFE_NO_PAD.encode(claims.to_string().as_bytes());
    format!("{header}.{payload}.sig")
}

fn load_tokens(
    storage: &StateDir,
    provider_account: &ProviderAccountId,
) -> Result<Option<OAuthTokens>, AgentError> {
    let stored =
        load_provider_account(storage, provider_account).map_err(|error| AgentError::Config {
            message: format!("failed to read {provider_account} OAuth credentials: {error}"),
        })?;
    Ok(stored.and_then(|stored| match stored.secret {
        StoredSecret::OAuth(tokens) => Some(tokens),
        StoredSecret::ApiKey(_) => None,
    }))
}

fn usable_without_refresh(tokens: &OAuthTokens, reason: RefreshReason<'_>) -> bool {
    match reason {
        RefreshReason::Proactive => !tokens.is_expired(),
        RefreshReason::Rejected(rejected) => {
            !rejected.contains(&tokens.access) && !tokens.is_hard_expired()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use caudra_storage::provider_accounts::{
        AccountIdentity, ProviderAccountName, StoredProviderAccount, save_provider_account,
    };
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::provider_accounts::{LoginCredential, save_login};

    const PROVIDER: &str = "test-oauth";
    const PROVIDER_ACCOUNT: &str = "personal";
    const CREATED_AT: u64 = 1_767_225_600_000;
    const HOUR_MS: u64 = 3_600_000;
    const ALMOST_EXPIRED_MS: u64 = 30_000;
    const REFUSED: &str = "refused";
    const REFUSED_GRANT: &str = r#"{"error":"invalid_grant"}"#;
    const ASKED_AGAIN: &str = "a login that ended must not be renewed";
    const SIGN_IN_AGAIN: &str = "`caudra auth login test-oauth --name personal`";

    fn provider_account() -> ProviderAccountId {
        ProviderAccountId::new(
            PROVIDER,
            ProviderAccountName::new(PROVIDER_ACCOUNT).unwrap(),
        )
    }

    fn save_tokens(storage: &StateDir, tokens: &OAuthTokens) {
        save_provider_account(
            storage,
            &provider_account(),
            &StoredProviderAccount {
                secret: StoredSecret::OAuth(tokens.clone()),
                identity: AccountIdentity::default(),
                created_at: CREATED_AT,
            },
        )
        .unwrap();
    }

    fn storage() -> (TempDir, StateDir) {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().to_path_buf());
        (temp, storage)
    }

    fn tokens(access: &str, refresh: &str, expires: u64) -> OAuthTokens {
        OAuthTokens {
            access: access.into(),
            refresh: refresh.into(),
            expires,
            refresh_expires: None,
            account_id: None,
        }
    }

    #[test]
    fn concurrent_refreshers_share_one_rotation() {
        let (_temp, storage) = storage();
        save_tokens(&storage, &tokens("old", "old-refresh", 0));
        let refreshes = Arc::new(AtomicUsize::new(0));
        let threads: Vec<_> = (0..2)
            .map(|_| {
                let storage = storage.clone();
                let refreshes = Arc::clone(&refreshes);
                std::thread::spawn(move || {
                    refresh_from_storage(
                        &storage,
                        &provider_account(),
                        RefreshReason::Proactive,
                        |_| {
                            refreshes.fetch_add(1, Ordering::SeqCst);
                            Ok(tokens(
                                "new",
                                "new-refresh",
                                now_millis().saturating_add(3_600_000),
                            ))
                        },
                    )
                    .unwrap()
                })
            })
            .collect();
        let refreshed: Vec<_> = threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect();

        assert_eq!(refreshes.load(Ordering::SeqCst), 1);
        assert!(refreshed.iter().all(|tokens| tokens.access == "new"));
        assert!(
            refreshed
                .iter()
                .all(|tokens| tokens.refresh == "new-refresh")
        );
    }

    #[test]
    fn a_provider_account_stored_at_a_root_renews_into_that_root() {
        let (_temp, storage) = storage();
        save_tokens(&storage, &tokens("old", "old-refresh", 0));
        let stored = load_provider_account(&storage, &provider_account())
            .unwrap()
            .unwrap();
        let resolved =
            ResolvedProviderAccount::stored_at(storage.clone(), provider_account(), stored);
        let renewed = ProviderAccountStore::for_provider_account(&resolved)
            .unwrap()
            .unwrap()
            .refresh(RefreshReason::Proactive, |_| {
                Ok(tokens(
                    "new",
                    "new-refresh",
                    now_millis().saturating_add(3_600_000),
                ))
            })
            .unwrap();

        assert_eq!(renewed.access, "new");
        assert!(matches!(
            load_provider_account(&storage, &provider_account()).unwrap().unwrap().secret,
            StoredSecret::OAuth(saved) if saved.access == "new"
        ));
    }

    #[test]
    fn proactive_retryable_failure_uses_hard_valid_access() {
        let (_temp, storage) = storage();
        let current = tokens("access", "refresh", now_millis().saturating_add(30_000));
        save_tokens(&storage, &current);

        let resolved = refresh_from_storage(
            &storage,
            &provider_account(),
            RefreshReason::Proactive,
            |_| Err(AgentError::api(500, "temporary").into()),
        )
        .unwrap();

        assert_eq!(resolved.access, current.access);
    }

    #[test]
    fn forced_refresh_does_not_fallback_to_rejected_access() {
        let (_temp, storage) = storage();
        save_tokens(
            &storage,
            &tokens(
                "rejected",
                "refresh",
                now_millis().saturating_add(3_600_000),
            ),
        );

        let rejected = vec!["rejected".into()];
        let error = refresh_from_storage(
            &storage,
            &provider_account(),
            RefreshReason::Rejected(&rejected),
            |_| Err(AgentError::api(500, "temporary").into()),
        )
        .unwrap_err();

        assert!(matches!(error, AgentError::Api { status: 500, .. }));
    }

    #[test]
    fn changed_access_is_adopted_without_refresh() {
        let (_temp, storage) = storage();
        save_tokens(
            &storage,
            &tokens(
                "replacement",
                "replacement-refresh",
                now_millis().saturating_add(3_600_000),
            ),
        );

        let rejected = vec!["rejected".into()];
        let resolved = refresh_from_storage(
            &storage,
            &provider_account(),
            RefreshReason::Rejected(&rejected),
            |_| panic!("replacement credentials must not be refreshed"),
        )
        .unwrap();

        assert_eq!(resolved.access, "replacement");
    }

    #[test]
    fn rejected_refresh_response_is_not_persisted() {
        let (_temp, storage) = storage();
        let current = tokens("rejected", "current-refresh", 0);
        save_tokens(&storage, &current);
        let rejected = vec!["rejected".into()];

        let error = refresh_from_storage(
            &storage,
            &provider_account(),
            RefreshReason::Rejected(&rejected),
            |_| Ok(tokens("rejected", "replacement-refresh", u64::MAX)),
        )
        .unwrap_err();

        assert!(matches!(error, AgentError::Api { status: 401, .. }));
        assert_eq!(
            load_tokens(&storage, &provider_account()).unwrap(),
            Some(current)
        );
    }

    fn hour_ahead() -> u64 {
        now_millis() + HOUR_MS
    }

    fn refused(_: &OAuthTokens) -> Result<OAuthTokens, TokenError> {
        Err(TokenError::refused(400, REFUSED_GRANT, REFUSED.into()))
    }

    fn never(_: &OAuthTokens) -> Result<OAuthTokens, TokenError> {
        panic!("{ASKED_AGAIN}")
    }

    fn saved(storage: &StateDir) -> OAuthTokens {
        load_tokens(storage, &provider_account()).unwrap().unwrap()
    }

    #[test_case(400, r#"{"error":"invalid_grant","error_description":"expired"}"#, true ; "oauth_code")]
    #[test_case(400, r#"{"error":{"type":"invalid_grant"}}"#, true ; "nested_type")]
    #[test_case(401, r#"{"error":{"type":"invalid_request_error","code":"refresh_token_expired"}}"#, true ; "openai_nested_code_beside_a_type")]
    #[test_case(401, r#"{"error":"refresh_token_reused"}"#, true ; "openai_error_string")]
    #[test_case(401, r#"{"code":"refresh_token_invalidated"}"#, true ; "openai_top_level_code")]
    #[test_case(400, r#"{"error":"invalid_request"}"#, false ; "another_code")]
    #[test_case(429, r#"{"error":{"type":"requests","code":"rate_limit_exceeded"}}"#, false ; "another_nested_code")]
    #[test_case(500, "oops", false ; "no_json")]
    fn only_a_refused_grant_ends_a_login(status: u16, body: &str, ends: bool) {
        let error = TokenError::refused(status, body, REFUSED.into());
        assert_eq!(matches!(error, TokenError::InvalidGrant(_)), ends);
        assert_eq!(AgentError::from(error).is_auth_error(), ends);
    }

    #[test]
    fn a_refused_grant_ends_the_login_and_is_never_sent_again() {
        let (_temp, storage) = storage();
        save_tokens(&storage, &tokens("access", "refresh", 0));
        let id = provider_account();

        for refresh in [refused, never] {
            let error =
                refresh_from_storage(&storage, &id, RefreshReason::Proactive, refresh).unwrap_err();
            assert!(error.is_auth_error());
            assert!(error.to_string().contains(SIGN_IN_AGAIN), "{error}");
        }
        assert!(saved(&storage).refresh_ended());
    }

    #[test]
    fn a_failed_refresh_does_not_end_the_login() {
        let (_temp, storage) = storage();
        let current = tokens("access", "refresh", 0);
        save_tokens(&storage, &current);

        refresh_from_storage(
            &storage,
            &provider_account(),
            RefreshReason::Proactive,
            |_| Err(AgentError::api(500, "temporary").into()),
        )
        .unwrap_err();

        assert_eq!(saved(&storage), current);
    }

    #[test]
    fn an_ended_login_keeps_its_access_token_until_that_expires() {
        let (_temp, storage) = storage();
        let ended = OAuthTokens {
            refresh_expires: Some(0),
            ..tokens("access", "refresh", now_millis() + ALMOST_EXPIRED_MS)
        };
        save_tokens(&storage, &ended);

        let kept = refresh_from_storage(
            &storage,
            &provider_account(),
            RefreshReason::Proactive,
            never,
        );

        assert_eq!(kept.unwrap(), ended);
    }

    #[test]
    fn a_login_refused_with_its_access_token_is_over_at_once() {
        let (_temp, storage) = storage();
        save_tokens(&storage, &tokens("access", "refresh", hour_ahead()));
        let id = provider_account();
        let rejected = vec!["access".into()];

        refresh_from_storage(&storage, &id, RefreshReason::Rejected(&rejected), refused)
            .unwrap_err();

        assert!(saved(&storage).login_ends_at().unwrap() <= now_millis());
        refresh_from_storage(&storage, &id, RefreshReason::Proactive, never).unwrap_err();
    }

    #[test]
    fn a_new_sign_in_replaces_an_ended_login() {
        let (_temp, storage) = storage();
        save_tokens(&storage, &tokens("access", "refresh", 0));
        let id = provider_account();
        refresh_from_storage(&storage, &id, RefreshReason::Proactive, refused).unwrap_err();
        let login = LoginCredential {
            secret: StoredSecret::OAuth(tokens("new", "new-refresh", hour_ahead())),
            identity: AccountIdentity::default(),
        };

        save_login(&storage, PROVIDER, login, Some(&id.name)).unwrap();

        let tokens = refresh_from_storage(&storage, &id, RefreshReason::Proactive, never).unwrap();
        assert_eq!(tokens.access, "new");
        assert_eq!(tokens.login_ends_at(), None);
    }
}
