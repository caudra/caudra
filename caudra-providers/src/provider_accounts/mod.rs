//! Native multi-account providers. Every provider slug resolves to a pool of
//! named provider accounts, and a routing provider sends each conversation to one of
//! them, keeping it there while its prompt cache is warm.

pub mod across;
mod health;
pub mod hub;
mod keepalive;
pub mod login;
pub mod login_flow;
pub mod manage;
pub mod policy;
pub mod quota;
pub mod registry;
pub mod resolved;
pub mod route;
mod router;

pub use across::{CrossRoute, cross_route, spent_until};
pub use health::{QUOTA_STALE, quota_window};
pub use keepalive::start_provider_account_refresh;
pub use login::{
    LoginCredential, LoginTarget, RenewLoginError, SavedLogin, login_target, renew_login,
    save_login, suggest_provider_account_name,
};
pub use manage::{
    EditableProviderAccounts, PoolChange, PoolChangeError, PoolChanged, RenameFollower, SignedOut,
    change_pool, change_provider_order, editable_provider_accounts, forget_provider_account,
    install_rename_follower, move_provider_account, orderable, pinnable,
    provider_accounts_revision, rename_provider_account, set_provider_order, set_strategy,
    set_thresholds, sign_out, takes_fallback, takes_lend_only,
};
pub use quota::{QuotaWindow, WindowKind};
pub(crate) use registry::no_account;
pub use registry::{
    LOGIN_ENDS_SOON, LoginEnd, NextUp, PoolStatus, ProviderAccountKind,
    ProviderAccountOverrideError, ProviderAccountStatus, api_key_provider_account, check_provider,
    fetch_provider_account_usage, fetch_quota, follow_hub_rename, implicit_provider_account,
    invalidate, lend_only_here, lent_slot_name, listed_providers, oauth_provider_account,
    parse_provider_account_override, parse_provider_account_overrides, pool_status,
    provider_account_providers, report_reading_to_hub, require_provider_account,
    select_provider_account, set_process_selection,
};
pub use resolved::{CredentialSource, ProviderAccountSecret, ResolvedProviderAccount};
pub use route::{
    Failover, ProviderAccountAlternative, ProviderAccountExhaustion, ProviderAccountSwitch,
    ProviderAccountTier, RefusedProviderAccount, Reroute, RerouteReason, RoutedProviderAccount,
    SelectionMode, SwitchReason,
};
pub(crate) use router::RoutedProvider;
