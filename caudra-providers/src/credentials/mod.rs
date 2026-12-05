//! Native multi-credential providers. Every provider slug resolves to a pool of
//! named credentials, and a routing provider sends each conversation to one of
//! them, keeping it there while its prompt cache is warm.

pub mod across;
pub mod credential;
mod health;
pub mod hub;
mod keepalive;
pub mod login;
pub mod login_flow;
pub mod manage;
pub mod policy;
pub mod quota;
pub mod registry;
pub mod route;
mod router;

pub use across::{CrossRoute, cross_route};
pub use credential::{CredentialSecret, CredentialSource, ResolvedCredential};
pub use health::QUOTA_STALE;
pub use keepalive::start_credential_refresh;
pub use login::{
    LoginCredential, LoginTarget, SavedLogin, login_target, save_login, suggest_credential_name,
};
pub use manage::{
    EditableCredentials, PoolChange, PoolChangeError, PoolChanged, SignedOut, change_pool,
    change_provider_order, credentials_revision, editable_credentials, forget_credential,
    move_credential, orderable, pinnable, rename_credential, set_provider_order, set_strategy,
    set_thresholds, sign_out, takes_fallback, takes_lend_only,
};
pub use quota::{QuotaWindow, WindowKind};
pub use registry::{
    CredentialKind, CredentialOverrideError, CredentialStatus, NextUp, PoolStatus,
    api_key_credential, credential_providers, fetch_credential_usage, fetch_quota, invalidate,
    lend_only_here, listed_providers, oauth_credential, parse_credential_override,
    parse_credential_overrides, pool_status, report_reading_to_hub, require_credential,
    select_credential, set_process_selection,
};
pub use route::{
    CredentialAlternative, CredentialExhaustion, CredentialSwitch, CredentialTier, Failover,
    Reroute, RerouteReason, RoutedCredential, SelectionMode, SwitchReason,
};
pub(crate) use router::RoutedProvider;
