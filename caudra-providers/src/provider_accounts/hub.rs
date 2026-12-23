//! Hub provider accounts. The hub that manages a node keeps the credentials, as
//! ordinary stored provider accounts, and lists which of them each node may use. A
//! node holds only what the hub lends, in memory, through the process-wide
//! [`HubLeases`] its link client installs, and only the hub ever
//! refreshes a token.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::str::FromStr;
use std::sync::{Arc, PoisonError, RwLock};

use caudra_config::api_key::ApiKeySetting;
use caudra_config::decisions::DecisionEndpoint;
use caudra_config::embeddings::EmbeddingEndpoint;
use caudra_config::named_endpoint::ModelClass;
use caudra_config::providers::{
    ModelDef, ModelFields, ModelPurpose, Protocol, ProviderDef, ProvidersConfig, PurposeModels,
    builtin_provider, replace_hub_defined,
};
use caudra_storage::StateDir;
use caudra_storage::auth::OAuthTokens;
use caudra_storage::log::HIDDEN_URL;
use caudra_storage::provider_accounts::{
    ProviderAccountId, ProviderAccountName, StoredProviderAccountHealth, StoredSecret,
    list_provider_accounts, list_providers_with_accounts, load_provider_account,
};
use event_listener::Event;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::registry::KEYLESS_PROVIDER_ACCOUNT;
use super::resolved::ProviderAccountSecret;
use crate::AgentError;
use crate::model_data::current;
use crate::provider::ProviderKind;
use crate::providers::copilot::auth::{self as copilot, CopilotIdentity};
use crate::providers::oauth::{RefreshReason, TokenError, refresh_from_storage};
use crate::providers::{anthropic, openai, xai};
use crate::providers::{custom, dynamic};

type Refresh = fn(&OAuthTokens) -> Result<OAuthTokens, TokenError>;

const NO_HUB: &str = "no hub lends this server";
const ORIGIN_DOMAIN: &[u8] = b"caudra hub provider account origin\0";
const NOT_LEASABLE: &str = "a hub lends a Copilot account only when its own GitHub sign-in got the token, never one from gh, the environment, or a paste";

/// How a hub provider account signs in, which is all a node learns of it before a
/// lease.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HubProviderAccountKind {
    Subscription,
    ApiKey,
    /// A custom provider of the hub's that runs with no key, which needs no
    /// lease.
    Keyless,
}

/// One provider account the hub stores, without its secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultProviderAccount {
    pub provider: String,
    pub provider_account: ProviderAccountName,
    pub kind: HubProviderAccountKind,
    /// A digest of an API key and its host, which moves when the key is
    /// replaced, so the hub withdraws what it lent of the old one.
    pub key_digest: Option<String>,
    /// What stays the same when the account is renamed: [`origin`].
    pub origin: Option<String>,
    /// Whether the hub may lend it at all.
    pub leasable: bool,
}

/// Whether a hub may lend a provider account of `provider` that signs in with
/// `secret`. Copilot signs every request with the GitHub token itself, so
/// the hub lends one only when Caudra's own device sign-in got it with no
/// scope beyond `read:user`.
pub fn leasable(provider: &str, secret: &StoredSecret) -> bool {
    CopilotIdentity::from_slug(provider).is_none()
        || matches!(secret, StoredSecret::ApiKey(credentials) if copilot::lendable(credentials))
}

/// Whether the hub whose store is `dir` may lend `provider`'s `provider_account`,
/// which it may when it stores no such provider account, as lending one finds out.
pub fn stored_leasable(
    dir: &StateDir,
    provider: &str,
    provider_account: &ProviderAccountName,
) -> Result<bool, AgentError> {
    Ok(load_provider_account(
        dir,
        &ProviderAccountId::new(provider, provider_account.clone()),
    )?
    .is_none_or(|stored| leasable(provider, &stored.secret)))
}

/// A custom provider of the hub's own, as a node it lends the provider's
/// provider accounts to builds them: its definition but for how it signs in.
#[derive(Debug, Clone)]
pub struct CustomProvider {
    pub slug: String,
    pub name: String,
    pub protocol: Protocol,
    pub base_url: String,
    /// Whether the node asks the endpoint which models it serves.
    pub discover_models: bool,
    pub default_model: Option<String>,
    pub purposes: HashMap<ModelPurpose, PurposeModels>,
    pub model_defaults: Option<ModelFields>,
    pub models: Vec<ModelDef>,
}

impl CustomProvider {
    /// What `definition` lends under `slug`, `None` without a protocol or a
    /// base URL.
    pub fn of(slug: &str, definition: &ProviderDef) -> Option<Self> {
        Some(Self {
            slug: slug.to_owned(),
            name: definition
                .display_name
                .clone()
                .unwrap_or_else(|| slug.to_owned()),
            protocol: definition.protocol?,
            base_url: definition.base_url.clone()?,
            discover_models: definition.discover_models,
            default_model: definition.default_model.clone(),
            purposes: definition.purposes.clone(),
            model_defaults: definition.model_defaults.clone(),
            models: definition.models.clone(),
        })
    }

    /// The definition a node holds: no key, no variable to read one from,
    /// and no provider account of its own, so it signs in only with what the hub
    /// lends.
    pub fn definition(self) -> ProviderDef {
        ProviderDef {
            display_name: Some(self.name),
            protocol: Some(self.protocol),
            base_url: Some(self.base_url),
            default_model: self.default_model,
            discover_models: self.discover_models,
            model_defaults: self.model_defaults,
            purposes: self.purposes,
            models: self.models,
            ..ProviderDef::default()
        }
    }
}

/// `provider` as one of the custom providers `config` defines, `None` for
/// one Caudra or the catalog knows, or one a hub defined.
pub fn custom_provider(config: &ProvidersConfig, provider: &str) -> Option<CustomProvider> {
    CustomProvider::of(provider, custom::own_definition(provider, config)?)
}

/// Whether this machine answers to `slug` without a hub: a built-in, a
/// catalog provider, or one its own `providers.toml` names.
pub fn names_own_provider(slug: &str) -> bool {
    let config = ProvidersConfig::load();
    ProviderKind::from_str(slug).is_ok()
        || dynamic::display_name(slug).is_some()
        || builtin_provider(slug).is_some()
        || current().catalog.provider(slug).is_some()
        || (config.get(slug).is_some() && !config.is_hub_defined(slug))
}

/// Whether a built-in or dynamic provider answers to `slug`, so its
/// `providers.toml` table changes that provider rather than defining one.
pub fn built_in(slug: &str) -> bool {
    custom::answers_itself(slug)
}

/// The hub provider accounts this node may use, as last told, none without a hub.
pub fn hub_assignments() -> Vec<HubAssignment> {
    hub_leases().map_or_else(Vec::new, |hub| hub.assigned())
}

/// Makes `defined` the providers the managing hub defines, in this
/// process's memory only, and answers the slugs that came or went, whose
/// pools the caller rebuilds with [`super::invalidate`]. Each signs in only
/// with what the hub lends, never with a key of this machine's.
pub fn define_hub_providers(defined: Vec<CustomProvider>) -> HashSet<String> {
    let defined: BTreeMap<_, _> = defined
        .into_iter()
        .map(|provider| (provider.slug.clone(), provider.definition()))
        .collect();
    let mut slugs: HashSet<String> = defined.keys().cloned().collect();
    slugs.extend(replace_hub_defined(defined).into_keys());
    slugs
}

/// One of a hub's provider accounts this node may use, as the node keeps it: by the
/// hub's id and the hub's own name for the provider account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubAssignment {
    pub hub: String,
    pub provider: String,
    pub provider_account: ProviderAccountName,
    pub kind: HubProviderAccountKind,
}

/// The hub `hub` renamed its `provider` account `from`, which it lends this
/// node, to `to`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubRename {
    pub hub: String,
    pub provider: String,
    pub from: ProviderAccountName,
    pub to: ProviderAccountName,
    /// The name this process's pool gave `from`, while it was loaded.
    pub slot: Option<ProviderAccountName>,
}

/// What a hub lent for one of its provider accounts: an access token without the
/// refresh token that renews it, or an API key.
#[derive(Clone, PartialEq, Eq)]
pub enum Lease {
    Access(OAuthTokens),
    ApiKey { key: String, host: Option<String> },
}

impl fmt::Debug for Lease {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Access(_) => "Lease::Access",
            Self::ApiKey { .. } => "Lease::ApiKey",
        })
    }
}

impl From<Lease> for ProviderAccountSecret {
    fn from(lease: Lease) -> Self {
        match lease {
            Lease::Access(tokens) => Self::OAuth(tokens),
            Lease::ApiKey { key, host } => Self::ApiKey { key, host },
        }
    }
}

/// A node's view of the hubs that lend it provider accounts. The link client
/// implements it, so this crate never depends on the server.
pub trait HubLeases: Send + Sync {
    /// The provider accounts this node may use, as last told, while a hub is
    /// unreachable too.
    fn assigned(&self) -> Vec<HubAssignment>;

    /// The lease held now, without asking the hub.
    fn held(
        &self,
        hub: &str,
        provider: &str,
        provider_account: &ProviderAccountName,
    ) -> Option<Lease>;

    /// Asks the hub for a lease. `rejected` is the access token a provider
    /// refused. Blocks, so async code calls it off the runtime's workers.
    fn lease(
        &self,
        hub: &str,
        provider: &str,
        provider_account: &ProviderAccountName,
        rejected: Option<&str>,
    ) -> Result<Lease, AgentError>;

    /// Tells the hub what this node last read of the provider account's quota.
    fn report_quota(
        &self,
        hub: &str,
        provider: &str,
        provider_account: &ProviderAccountName,
        reading: &StoredProviderAccountHealth,
    );

    /// The decision and embedding endpoints the managing hub lends now.
    fn lent_endpoints(&self) -> LentEndpoints {
        LentEndpoints::default()
    }

    /// The key the hub leases for `class`'s lent endpoint `name` now, for
    /// the definition whose [`Lent::definition`] is `definition`, without
    /// asking, `None` once its lease ended or the definition moved on.
    fn lent_key(&self, _class: ModelClass, _name: &str, _definition: &str) -> Option<String> {
        None
    }

    /// Screens what the hub lends again against this machine's own
    /// endpoints, after its `providers.toml` may have changed, and tells the
    /// hub of a name now taken.
    fn rescreen(&self) {}

    /// The MCP servers the managing hub lends now, and those it lends that
    /// this node refused.
    fn lent_mcp(&self) -> LentMcp {
        LentMcp::default()
    }

    /// What the lent MCP server `server` signs in with, for the lend
    /// [`LentMcpServer::definition`] names as `lend`: the one held, unless
    /// it is `rejected`, the one the server just turned away, else a new
    /// lease asked of the hub. Blocks, so async code calls it off the
    /// runtime's workers.
    fn lent_mcp_credential(
        &self,
        _server: &str,
        _lend: &str,
        _rejected: Option<&LentMcpCredential>,
    ) -> Result<LentMcpCredential, LentMcpRefusal> {
        Err(LentMcpRefusal::Refused(NO_HUB.into()))
    }
}

/// What a hub lends a node for one of its MCP servers: its own OAuth
/// sign-in's access token, or the values of its headers by name. No
/// `Debug` output shows either.
#[derive(Clone, PartialEq, Eq)]
pub enum LentMcpCredential {
    Bearer(String),
    Headers(BTreeMap<String, String>),
}

impl fmt::Debug for LentMcpCredential {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Bearer(_) => "LentMcpCredential::Bearer",
            Self::Headers(_) => "LentMcpCredential::Headers",
        })
    }
}

/// Why a node holds nothing to sign in to a lent MCP server with.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LentMcpRefusal {
    /// The hub is signed out of the server, or the server refused the
    /// hub's sign-in when the hub renewed it, until someone signs in on
    /// the hub again.
    #[error("the hub that lends this server is signed out of it; sign in to it on the hub")]
    SignedOut,
    #[error("{0}")]
    Refused(String),
}

/// How a lent MCP server signs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LentMcpAuth {
    None,
    Headers,
    OAuth,
}

/// A remote MCP server the managing hub lends, as this process holds it in
/// memory: where it sends, how long it waits, whether it may reach a
/// private address, how it signs in, and `definition`, which binds it to
/// its lend: the tenure the hub lent it in and the digest of its
/// definition, which whatever it signs in with is leased for alone.
/// `url_mark`, the hub's mark of a URL it read from a variable or a file,
/// marks one this process sends to but never shows or logs.
#[derive(Clone, PartialEq, Eq)]
pub struct LentMcpServer {
    pub name: String,
    pub url: String,
    pub url_mark: Option<String>,
    pub timeout_ms: u64,
    pub allow_private: bool,
    pub auth: LentMcpAuth,
    pub definition: String,
}

/// Shows a hidden URL as [`HIDDEN_URL`].
impl fmt::Debug for LentMcpServer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LentMcpServer")
            .field("name", &self.name)
            .field(
                "url",
                &match self.url_mark {
                    Some(_) => HIDDEN_URL,
                    None => &self.url,
                },
            )
            .field("url_mark", &self.url_mark)
            .field("timeout_ms", &self.timeout_ms)
            .field("allow_private", &self.allow_private)
            .field("auth", &self.auth)
            .field("definition", &self.definition)
            .finish()
    }
}

/// A server the managing hub lends that this node refused, and the code
/// that says why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusedMcp {
    pub name: String,
    pub code: String,
}

/// The MCP servers the hub `hub` lends now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LentMcp {
    pub hub: String,
    pub servers: Vec<LentMcpServer>,
    pub refused: Vec<RefusedMcp>,
}

/// What the installed [`HubLeases`] lends of MCP, none without one.
pub fn lent_mcp() -> LentMcp {
    hub_leases().map(|hub| hub.lent_mcp()).unwrap_or_default()
}

/// [`HubLeases::lent_mcp_credential`] of the installed one, refused
/// without one.
pub fn lent_mcp_credential(
    server: &str,
    lend: &str,
    rejected: Option<&LentMcpCredential>,
) -> Result<LentMcpCredential, LentMcpRefusal> {
    hub_leases()
        .ok_or_else(|| LentMcpRefusal::Refused(NO_HUB.into()))?
        .lent_mcp_credential(server, lend, rejected)
}

/// A decision or embedding endpoint the managing hub lends, as this process
/// holds it in memory: its definition, marked [`DecisionEndpoint::lent`] or
/// [`EmbeddingEndpoint::lent`], whether the hub leases a key for it, the
/// digest of the definition, which a key is leased for alone, and the
/// origin that stays with it when the hub renames it, if the hub gave one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lent<E> {
    pub endpoint: E,
    pub keyed: bool,
    pub definition: String,
    pub origin: Option<String>,
}

/// What the hub `hub` lends now, in the tenure `tenure` names.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LentEndpoints {
    pub hub: String,
    pub tenure: String,
    pub decisions: Vec<Lent<DecisionEndpoint>>,
    pub embeddings: Vec<Lent<EmbeddingEndpoint>>,
}

/// What the installed [`HubLeases`] lends, none without one.
pub fn lent_endpoints() -> LentEndpoints {
    hub_leases()
        .map(|hub| hub.lent_endpoints())
        .unwrap_or_default()
}

/// [`HubLeases::rescreen`] of the installed one.
pub fn rescreen_lent() {
    if let Some(hub) = hub_leases() {
        hub.rescreen();
    }
}

/// The key the hub leases now for `class`'s lent endpoint `name`, as
/// `definition` defines it.
pub fn lent_key(class: ModelClass, name: &str, definition: &str) -> Option<String> {
    hub_leases().and_then(|hub| hub.lent_key(class, name, definition))
}

static HUB_LEASES: RwLock<Option<Arc<dyn HubLeases>>> = RwLock::new(None);
static PROVIDERS_CHANGED: Event = Event::new();

/// Wakes every [`follow_hub_providers`]: the providers a hub defines
/// or the provider accounts it lends changed, and their pools read them again.
pub fn notify_hub_providers_changed() {
    PROVIDERS_CHANGED.notify(usize::MAX);
}

/// Runs `changed` after each [`notify_hub_providers_changed`] from the call on,
/// until it answers false. It listens again before running `changed`, so a
/// change while that lists the models still wakes it.
pub fn follow_hub_providers(
    mut changed: impl FnMut() -> bool + Send + 'static,
) -> impl Future<Output = ()> + Send + 'static {
    let mut listener = PROVIDERS_CHANGED.listen();
    async move {
        loop {
            listener.await;
            listener = PROVIDERS_CHANGED.listen();
            if !changed() {
                return;
            }
        }
    }
}

/// Makes `hub` the source of every hub provider account this process lists.
pub fn install_hub_leases(hub: Arc<dyn HubLeases>) {
    *HUB_LEASES.write().unwrap_or_else(PoisonError::into_inner) = Some(hub);
    super::registry::invalidate(None);
}

pub(crate) fn hub_leases() -> Option<Arc<dyn HubLeases>> {
    HUB_LEASES
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Every provider account stored in `dir`, by provider then name, and the one
/// provider account of each of this machine's own custom providers that runs with
/// no key. A Copilot token signs in to a subscription just as a login does.
pub fn vault(dir: &StateDir) -> Result<Vec<VaultProviderAccount>, AgentError> {
    let mut listed = Vec::new();
    let stored = list_providers_with_accounts(dir)?;
    let config = ProvidersConfig::load();
    let mut keyless: Vec<&String> = config
        .providers
        .iter()
        .filter(|(slug, definition)| {
            definition
                .api_key
                .as_ref()
                .is_some_and(ApiKeySetting::is_disabled)
                && definition.accounts.is_empty()
                && !stored.contains(slug)
                && custom::own_definition(slug, &config).is_some()
        })
        .map(|(slug, _)| slug)
        .collect();
    keyless.sort();
    if let Ok(provider_account) = ProviderAccountName::new(KEYLESS_PROVIDER_ACCOUNT) {
        listed.extend(keyless.into_iter().map(|provider| VaultProviderAccount {
            provider: provider.clone(),
            provider_account: provider_account.clone(),
            kind: HubProviderAccountKind::Keyless,
            key_digest: None,
            origin: None,
            leasable: true,
        }));
    }
    for provider in stored {
        for (provider_account, stored) in list_provider_accounts(dir, &provider)? {
            let (kind, key_digest) = match &stored.secret {
                StoredSecret::OAuth(_) => (HubProviderAccountKind::Subscription, None),
                StoredSecret::ApiKey(credentials) => {
                    let kind = match CopilotIdentity::from_slug(&provider) {
                        Some(_) => HubProviderAccountKind::Subscription,
                        None => HubProviderAccountKind::ApiKey,
                    };
                    let digest = key_digest(&credentials.api_key, credentials.host.as_deref());
                    (kind, Some(digest))
                }
            };
            listed.push(VaultProviderAccount {
                leasable: leasable(&provider, &stored.secret),
                origin: Some(origin(&provider, stored.created_at, key_digest.as_deref())),
                provider: provider.clone(),
                provider_account,
                kind,
                key_digest,
            });
        }
    }
    Ok(listed)
}

/// A digest of what a rename keeps of a stored provider account of
/// `provider`: when it first signed in, and `key_digest` for a key, which
/// tells two keys saved at once apart. A node matches it to follow a rename.
fn origin(provider: &str, created_at: u64, key_digest: Option<&str>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(ORIGIN_DOMAIN);
    hasher.update(provider.as_bytes());
    hasher.update([0]);
    hasher.update(created_at.to_be_bytes());
    if let Some(key_digest) = key_digest {
        hasher.update(key_digest.as_bytes());
    }
    hex(hasher)
}

/// A digest of `key` for `host`, which moves when the key is replaced and
/// never shows it.
pub fn key_digest(key: &str, host: Option<&str>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(key.as_bytes());
    if let Some(host) = host {
        hasher.update([0]);
        hasher.update(host.as_bytes());
    }
    hex(hasher)
}

fn hex(hasher: Sha256) -> String {
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// What the hub whose store is `dir` lends for `provider`'s `provider_account`, or
/// `None` when it stores no such provider account. A subscription's token is renewed
/// here, under the provider account's lock, when it is near expiry or when
/// `rejected` is still the current one, so however many nodes ask, one
/// refresh runs. A stale rejection gets the current token back.
pub fn lend(
    dir: &StateDir,
    provider: &str,
    provider_account: &ProviderAccountName,
    rejected: Option<&str>,
) -> Result<Option<Lease>, AgentError> {
    let refresh: Option<Refresh> = match provider {
        anthropic::PROVIDER => Some(anthropic::auth::refresh_tokens),
        openai::auth::PROVIDER => Some(openai::auth::refresh_tokens),
        xai::auth::PROVIDER => Some(xai::auth::refresh_tokens),
        _ => None,
    };
    lend_with(
        dir,
        &ProviderAccountId::new(provider, provider_account.clone()),
        rejected,
        refresh,
    )
}

fn lend_with(
    dir: &StateDir,
    id: &ProviderAccountId,
    rejected: Option<&str>,
    refresh: Option<Refresh>,
) -> Result<Option<Lease>, AgentError> {
    let Some(stored) = load_provider_account(dir, id)? else {
        return Ok(None);
    };
    if !leasable(&id.provider, &stored.secret) {
        return Err(AgentError::Config {
            message: NOT_LEASABLE.into(),
        });
    }
    let tokens = match stored.secret {
        StoredSecret::ApiKey(credentials) => {
            return Ok(Some(Lease::ApiKey {
                key: credentials.api_key,
                host: credentials.host,
            }));
        }
        StoredSecret::OAuth(tokens) => tokens,
    };
    let rejected: Vec<String> = rejected.map(str::to_owned).into_iter().collect();
    let fresh = match refresh {
        Some(refresh) => {
            refresh_from_storage(dir, id, RefreshReason::for_rejected(&rejected), refresh)?
        }
        None => tokens,
    };
    Ok(Some(Lease::Access(OAuthTokens {
        refresh: String::new(),
        refresh_expires: None,
        ..fresh
    })))
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::fs::{self, OpenOptions};
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::process::{self, Child, Command, Stdio};
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    use caudra_config::providers::{base_url_env_var, custom_provider_def, save_custom_provider};
    use caudra_storage::auth::{KeyOrigin, ProviderCredentials};
    use caudra_storage::provider_accounts::{
        AccountIdentity, StoredProviderAccount, save_provider_account,
    };
    use serde_json::Value;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::RequestOptions;
    use crate::provider_accounts::registry::hub_provider_accounts_join;
    use crate::provider_accounts::resolved::{CredentialSource, ResolvedProviderAccount};
    use crate::providers::Timeouts;

    const CREATED_AT: u64 = 1_767_225_600_000;
    const PROVIDER_ACCOUNT: &str = "work";
    const MISSING: &str = "missing";
    const KEY_PROVIDER: &str = "openrouter";
    const ACCESS: &str = "access-canary";
    const REFRESH: &str = "refresh-canary";
    const STALE_ACCESS: &str = "stale-access";
    const KEY: &str = "sk-key";
    const OTHER_KEY: &str = "sk-other";
    const HOST: &str = "eu.example.com";
    const COPILOT: &str = "copilot";
    const RENEWED: &str = "renewed-access";
    const NODES: usize = 8;
    const NODE_PROCESSES: usize = 4;
    const LENDER_ENV: &str = "CAUDRA_TEST_HUB_LENDER_DIR";
    const LENDER_TEST: &str = "provider_accounts::hub::tests::separate_processes_and_the_hubs_own_session_renew_a_token_once";
    const REFRESH_LOG_FILE: &str = "refreshes.log";
    const BOUND_ENV: &str = "CAUDRA_TEST_HUB_BOUND_CONFIG";
    const BOUND_TEST: &str =
        "provider_accounts::hub::tests::a_hub_provider_sends_only_where_the_hub_said";
    const BOUND_DONE: &str = "the hub provider sent only where the hub said";
    const CONFIG_HOME_ENV: &str = "XDG_CONFIG_HOME";
    const HUB_SLUG: &str = "ninfer-bound";
    const HUB_URL: &str = "https://ninfer.example.com/v1";
    const OVERRIDE_URL: &str = "https://override.example.com/v1";
    const OWN_URL: &str = "https://own.example.com/v1";
    const MODEL: &str = "ninfer-large";

    static REFRESHES: AtomicUsize = AtomicUsize::new(0);
    static REFRESH_LOG: OnceLock<PathBuf> = OnceLock::new();

    fn stored(secret: StoredSecret) -> StoredProviderAccount {
        StoredProviderAccount {
            secret,
            identity: AccountIdentity::default(),
            created_at: CREATED_AT,
        }
    }

    fn oauth() -> StoredSecret {
        StoredSecret::OAuth(OAuthTokens {
            access: ACCESS.into(),
            refresh: REFRESH.into(),
            expires: u64::MAX,
            refresh_expires: None,
            account_id: None,
        })
    }

    fn key() -> StoredSecret {
        StoredSecret::ApiKey(ProviderCredentials {
            api_key: KEY.into(),
            host: None,
            origin: None,
        })
    }

    fn saved(provider: &str, secret: StoredSecret) -> (TempDir, StateDir, ProviderAccountName) {
        let temp = TempDir::new().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        let name = ProviderAccountName::new(PROVIDER_ACCOUNT).unwrap();
        save_provider_account(
            &dir,
            &ProviderAccountId::new(provider, name.clone()),
            &stored(secret),
        )
        .unwrap();
        (temp, dir, name)
    }

    #[test_case("anthropic", oauth(), HubProviderAccountKind::Subscription, false ; "login")]
    #[test_case(KEY_PROVIDER, key(), HubProviderAccountKind::ApiKey, true ; "key")]
    #[test_case(COPILOT, key(), HubProviderAccountKind::Subscription, true ; "copilot_token")]
    fn the_vault_lists_each_provider_account_by_how_it_signs_in(
        provider: &str,
        secret: StoredSecret,
        expected: HubProviderAccountKind,
        digested: bool,
    ) {
        let (_temp, dir, name) = saved(provider, secret);

        let listed = vault(&dir).unwrap();

        assert_eq!(listed.len(), 1);
        assert_eq!(
            (
                &listed[0].provider,
                &listed[0].provider_account,
                listed[0].kind
            ),
            (&provider.to_owned(), &name, expected)
        );
        assert_eq!(listed[0].key_digest.is_some(), digested);
    }

    fn signed_in_copilot(scope: &str) -> StoredSecret {
        StoredSecret::ApiKey(ProviderCredentials {
            api_key: KEY.into(),
            host: Some(HOST.into()),
            origin: Some(KeyOrigin::DeviceSignIn {
                scope: scope.into(),
            }),
        })
    }

    /// Caudra's Copilot provider signs each request with the stored GitHub
    /// token, so a hub lends only one its own device sign-in got for
    /// `read:user`, never one imported, pasted, or granted more.
    #[test_case(key(), false ; "imported_or_pasted")]
    #[test_case(oauth(), false ; "login_shaped")]
    #[test_case(signed_in_copilot("read:user,repo"), false ; "wider_scope")]
    #[test_case(signed_in_copilot("read:user"), true ; "device_sign_in")]
    fn a_copilot_provider_account_is_lent_only_from_a_read_user_device_sign_in(
        secret: StoredSecret,
        expected: bool,
    ) {
        let (_temp, dir, name) = saved(COPILOT, secret.clone());

        assert_eq!(leasable(COPILOT, &secret), expected);
        assert_eq!(stored_leasable(&dir, COPILOT, &name).unwrap(), expected);
        assert_eq!(vault(&dir).unwrap()[0].leasable, expected);
        let lent = lend(&dir, COPILOT, &name, None);
        if expected {
            assert_eq!(
                lent.unwrap(),
                Some(Lease::ApiKey {
                    key: KEY.into(),
                    host: Some(HOST.into()),
                })
            );
        } else {
            assert!(lent.is_err());
        }
    }

    #[test]
    fn a_new_key_moves_the_digest() {
        let first = key_digest(KEY, None);

        assert_ne!(first, key_digest(OTHER_KEY, None));
        assert_ne!(first, key_digest(KEY, Some(HOST)));
        assert!(!first.contains(KEY));
    }

    #[test]
    fn a_lease_carries_the_access_token_and_never_the_refresh_token() {
        let (_temp, dir, name) = saved(anthropic::PROVIDER, oauth());

        let lease = lend(&dir, anthropic::PROVIDER, &name, None)
            .unwrap()
            .unwrap();

        let Lease::Access(tokens) = lease else {
            panic!("expected an access lease");
        };
        assert_eq!(tokens.access, ACCESS);
        assert!(tokens.refresh.is_empty());
    }

    /// A node that reports a token the hub already replaced gets the
    /// current one back with no refresh, which would fail here for want of
    /// a network.
    #[test]
    fn a_stale_rejection_gets_the_current_token_without_a_refresh() {
        let (_temp, dir, name) = saved(anthropic::PROVIDER, oauth());

        let lease = lend(&dir, anthropic::PROVIDER, &name, Some(STALE_ACCESS))
            .unwrap()
            .unwrap();

        let Lease::Access(tokens) = lease else {
            panic!("expected an access lease");
        };
        assert_eq!(tokens.access, ACCESS);
    }

    fn counted_refresh(tokens: &OAuthTokens) -> Result<OAuthTokens, TokenError> {
        REFRESHES.fetch_add(1, Ordering::SeqCst);
        Ok(OAuthTokens {
            access: RENEWED.into(),
            ..tokens.clone()
        })
    }

    /// Every node that saw the same token refused asks at once, as the
    /// links of many nodes and processes do, and the hub renews it once.
    #[test]
    fn many_nodes_rejecting_one_token_renew_it_once() {
        let (_temp, dir, name) = saved(anthropic::PROVIDER, oauth());
        let id = ProviderAccountId::new(anthropic::PROVIDER, name);

        let leases: Vec<Option<Lease>> = thread::scope(|scope| {
            let asking: Vec<_> = (0..NODES)
                .map(|_| {
                    scope.spawn(|| {
                        lend_with(&dir, &id, Some(ACCESS), Some(counted_refresh)).unwrap()
                    })
                })
                .collect();
            asking
                .into_iter()
                .map(|asked| asked.join().unwrap())
                .collect()
        });

        assert_eq!(REFRESHES.load(Ordering::SeqCst), 1);
        for lease in leases {
            let Some(Lease::Access(tokens)) = lease else {
                panic!("expected an access lease");
            };
            assert_eq!(tokens.access, RENEWED);
        }
    }

    /// Notes each refresh in [`REFRESH_LOG`], which every process of
    /// [`separate_processes_and_the_hubs_own_session_renew_a_token_once`]
    /// appends to.
    fn logged_refresh(tokens: &OAuthTokens) -> Result<OAuthTokens, TokenError> {
        let log = REFRESH_LOG.get().expect("the test names its log");
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
            .unwrap();
        writeln!(file, "{}", process::id()).unwrap();
        Ok(OAuthTokens {
            access: RENEWED.into(),
            ..tokens.clone()
        })
    }

    /// The hub's vault in `dir`: what a node process asks it for after the
    /// provider refused [`ACCESS`].
    fn lend_as_a_node(dir: &Path) -> Option<Lease> {
        let state = StateDir::from_path(dir.to_path_buf());
        let id = ProviderAccountId::new(
            anthropic::PROVIDER,
            ProviderAccountName::new(PROVIDER_ACCOUNT).unwrap(),
        );
        lend_with(&state, &id, Some(ACCESS), Some(logged_refresh)).unwrap()
    }

    /// Node links in separate processes, and a session of the hub's own
    /// that signs in with the same provider account, all see one token refused at
    /// once: the provider account's lock lets one of them renew it.
    #[test]
    fn separate_processes_and_the_hubs_own_session_renew_a_token_once() {
        if let Some(dir) = env::var_os(LENDER_ENV) {
            let dir = PathBuf::from(dir);
            REFRESH_LOG.set(dir.join(REFRESH_LOG_FILE)).unwrap();
            let Some(Lease::Access(tokens)) = lend_as_a_node(&dir) else {
                panic!("expected an access lease");
            };
            assert_eq!(tokens.access, RENEWED);
            return;
        }
        let (temp, dir, name) = saved(anthropic::PROVIDER, oauth());
        REFRESH_LOG.set(temp.path().join(REFRESH_LOG_FILE)).unwrap();
        let nodes: Vec<Child> = (0..NODE_PROCESSES)
            .map(|_| {
                Command::new(env::current_exe().unwrap())
                    .args(["--exact", LENDER_TEST, "--nocapture"])
                    .env(LENDER_ENV, temp.path())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap()
            })
            .collect();
        let rejected = vec![ACCESS.to_owned()];

        let own = refresh_from_storage(
            &dir,
            &ProviderAccountId::new(anthropic::PROVIDER, name),
            RefreshReason::for_rejected(&rejected),
            logged_refresh,
        )
        .unwrap();

        for node in nodes {
            let output = node.wait_with_output().unwrap();
            assert!(output.status.success(), "{output:?}");
        }
        assert_eq!(own.access, RENEWED);
        let refreshes = fs::read_to_string(temp.path().join(REFRESH_LOG_FILE)).unwrap();
        assert_eq!(refreshes.lines().count(), 1, "{refreshes}");
    }

    #[test]
    fn a_key_is_lent_as_stored() {
        let (_temp, dir, name) = saved(KEY_PROVIDER, key());

        assert_eq!(
            lend(&dir, KEY_PROVIDER, &name, None).unwrap(),
            Some(Lease::ApiKey {
                key: KEY.into(),
                host: None,
            })
        );
    }

    #[test]
    fn a_provider_account_the_hub_does_not_store_lends_nothing() {
        let (_temp, dir, _) = saved(KEY_PROVIDER, key());

        let missing = ProviderAccountName::new(MISSING).unwrap();
        assert_eq!(lend(&dir, KEY_PROVIDER, &missing, None).unwrap(), None);
    }

    #[test]
    fn a_lease_never_prints_its_secret() {
        let lease = Lease::ApiKey {
            key: KEY.into(),
            host: None,
        };

        assert!(!format!("{lease:?}").contains(KEY));
    }

    /// Where a request with a key the hub lent goes: to the hub's base URL
    /// whatever `<SLUG>_BASE_URL` says, and nowhere once this machine's own
    /// `providers.toml` defines the slug, which refuses the hub's provider.
    /// Runs in a process of its own, with a config directory no other test
    /// shares and the override set.
    #[test]
    fn a_hub_provider_sends_only_where_the_hub_said() {
        if env::var_os(BOUND_ENV).is_none() {
            let config = TempDir::new().unwrap();
            let output = Command::new(env::current_exe().unwrap())
                .args(["--exact", BOUND_TEST, "--nocapture"])
                .env(BOUND_ENV, config.path())
                .env(CONFIG_HOME_ENV, config.path())
                .env(base_url_env_var(HUB_SLUG), OVERRIDE_URL)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            assert!(
                String::from_utf8_lossy(&output.stdout).contains(BOUND_DONE),
                "{output:?}"
            );
            return;
        }
        let defined = custom_provider_def(
            HUB_SLUG.into(),
            Protocol::Openai,
            HUB_URL.into(),
            vec![MODEL.into()],
            false,
        );
        define_hub_providers(vec![CustomProvider::of(HUB_SLUG, &defined).unwrap()]);
        let lent = ResolvedProviderAccount {
            id: ProviderAccountId::new(
                HUB_SLUG,
                ProviderAccountName::new(PROVIDER_ACCOUNT).unwrap(),
            ),
            secret: ProviderAccountSecret::ApiKey {
                key: KEY.into(),
                host: None,
            },
            source: CredentialSource::Hub {
                hub: HUB_SLUG.into(),
                provider_account: ProviderAccountName::new(PROVIDER_ACCOUNT).unwrap(),
            },
            identity: AccountIdentity::default(),
        };
        let provider = custom::create(HUB_SLUG, &lent, Timeouts::default()).unwrap();
        let model = custom::lookup_model(HUB_SLUG, MODEL).unwrap();
        let sent = provider
            .wire_request(
                &model,
                &[],
                "",
                &Value::Null,
                &RequestOptions::default(),
                None,
            )
            .unwrap();
        assert!(sent.url.starts_with(HUB_URL), "{}", sent.url);
        assert!(hub_provider_accounts_join(
            &ProvidersConfig::load(),
            HUB_SLUG
        ));

        save_custom_provider(
            HUB_SLUG.into(),
            custom_provider_def(
                HUB_SLUG.into(),
                Protocol::Openai,
                OWN_URL.into(),
                Vec::new(),
                false,
            ),
        )
        .unwrap();

        let config = ProvidersConfig::load();
        assert!(config.refuses_hub_provider(HUB_SLUG));
        assert!(!hub_provider_accounts_join(&config, HUB_SLUG));
        assert!(names_own_provider(HUB_SLUG));
        println!("{BOUND_DONE}");
    }
}
