//! Native multi-account providers. Every provider slug resolves to a pool of
//! named accounts, and a routing provider sends each conversation to one of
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
pub use credential::{AccountCredential, AccountSecret, CredentialSource};
pub use health::QUOTA_STALE;
pub use keepalive::start_account_refresh;
pub use login::{
    LoginCredential, LoginTarget, SavedLogin, login_target, save_login, suggest_account_name,
};
pub use manage::{
    EditableAccounts, PoolChange, PoolChangeError, PoolChanged, SignedOut, accounts_revision,
    change_pool, change_provider_order, editable_accounts, forget_account, move_credential,
    orderable, pinnable, rename_credential, set_provider_order, set_strategy, set_thresholds,
    sign_out, takes_fallback, takes_lend_only,
};
pub use quota::{QuotaWindow, WindowKind};
pub use registry::{
    AccountKind, AccountOverrideError, AccountStatus, NextUp, PoolStatus, account_providers,
    api_key_account, fetch_account_usage, fetch_quota, invalidate, lend_only_here,
    listed_providers, oauth_account, parse_account_override, parse_account_overrides, pool_status,
    report_reading_to_hub, require_account, select_account, set_process_selection,
};
pub use route::{
    AccountAlternative, AccountExhaustion, AccountSwitch, AccountTier, Failover, Reroute,
    RerouteReason, RoutedAccount, SelectionMode, SwitchReason,
};
pub(crate) use router::RoutedProvider;
