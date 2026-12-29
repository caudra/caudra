//! Apps in an agent process: the invocation service every session shares, the limits and network
//! policy `[apps]` sets, the transport their requests go out on, and the user's connections.
//! The binary installs the transport, so this crate needs no HTTP client of its own.
//!
//! Connections go through an integrations hub of this process, opened on the state directory
//! `caudra serve` saves them in, rather than through the server: a session must reach them
//! whether or not a server runs. The hub here only reads what the server writes. It reads the
//! connection list again on every call and before a publish lists them, and a token from disk on
//! each call, so a connection the server adds, replaces or removes takes effect on the next call.
//! App calls never use or fill an answer cache, but a write drops only this hub's: the server's
//! hub keeps its own answers, so the web UI may show what a service held before an app's write
//! until they go stale. Each hub has its own per-connection request budget, so a server and a
//! session together may send up to twice a service's in-flight cap.

pub mod decisions;
pub mod embeddings;
pub mod endpoints;
pub mod health;
pub mod held;
pub mod host;
pub mod mcp;
pub mod models;
pub mod skill;

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, LazyLock, Mutex, PoisonError, RwLock};
use std::time::Duration;

use caudra_apps::bindings::Available;
use caudra_apps::connections::through_hub;
use caudra_apps::{
    AppLimits, Apps, ConnectionAnswer, ConnectionCall, FailureKind, HostFailure, HttpAnswer,
    InvokeError, OutboundRequest, TriggerPolicy,
};
use caudra_config::AppsConfig;
use caudra_config::decisions::DecisionsConfig;
use caudra_config::limits::Refusal;
use caudra_config::shell_env::ShellEnvConfig;
use caudra_config::spaces::SpaceContext;
use caudra_integrations::connection::Http;
use caudra_integrations::cutoff::Cutoff;
use caudra_integrations::hub::AppConnection;
use caudra_integrations::{Hub, default_transport};
use caudra_storage::StateDir;
use caudra_storage::sessions::{SessionDatabase, SessionError};
use caudra_storage::spaces::ItemKind;
use thiserror::Error;

pub use self::decisions::decisions_target;
pub use self::embeddings::embeddings_target;
use self::host::{AgentAppHost, SecretSources};
pub use self::models::ModelAccess;
use crate::cancel::CancelToken;
use crate::secrets::scope::SpaceShellEnv;

/// A request on its way. Dropping it cancels the request.
pub type Sending = Pin<Box<dyn Future<Output = Result<HttpAnswer, HostFailure>> + Send>>;

/// Sends apps' requests once, without retries, following only same-origin redirects.
pub trait AppTransport: Send + Sync {
    /// Refuses loopback and private hosts unless `allow_private_network`.
    fn send(&self, request: OutboundRequest, allow_private_network: bool) -> Sending;
}

#[derive(Debug, Error)]
pub enum OpenError {
    #[error("the app database did not open: {0}")]
    Database(#[from] SessionError),
    #[error(transparent)]
    Apps(#[from] InvokeError),
}

#[derive(Clone, Default)]
struct Settings {
    config: AppsConfig,
    shell_env: ShellEnvConfig,
    transport: Option<Arc<dyn AppTransport>>,
    /// The global `[decisions]`, which `ctx.decisions` joins with the endpoint active at the call.
    decisions: DecisionsConfig,
    models: ModelAccess,
    tools: ToolLists,
}

/// The global `[agent]` `disabled_tools` and `allowed_tools`, which hold `ctx.mcp` to the MCP
/// tools a session may reach.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolLists {
    pub disabled: Vec<String>,
    pub allowed: Vec<String>,
}

static SETTINGS: LazyLock<RwLock<Settings>> = LazyLock::new(RwLock::default);
static SHARED: LazyLock<Mutex<HashMap<PathBuf, Arc<Apps>>>> = LazyLock::new(Mutex::default);
static HUBS: LazyLock<Mutex<HashMap<PathBuf, Arc<HubConnections>>>> = LazyLock::new(Mutex::default);

/// The user's connections, and calls through them that add the credential. Blocking.
pub trait Connections: Send + Sync {
    /// Every saved connection, read again.
    fn available(&self) -> Result<Vec<Available>, String>;
    /// Sends nothing once `cutoff` passes.
    fn call(&self, call: ConnectionCall, cutoff: Arc<Cutoff>) -> ConnectionAnswer;
}

/// The connections `caudra serve` saved in a state directory.
pub struct HubConnections(Hub);

impl Connections for HubConnections {
    fn available(&self) -> Result<Vec<Available>, String> {
        self.0
            .app_connections()
            .map(|connections| connections.into_iter().map(available).collect())
            .map_err(|error| error.to_string())
    }

    fn call(&self, call: ConnectionCall, cutoff: Arc<Cutoff>) -> ConnectionAnswer {
        through_hub(&self.0, call, cutoff)
    }
}

/// A connection as a publish offers it: by id, and by its user and host.
fn available(connection: AppConnection) -> Available {
    let label = match connection.identity.as_str() {
        "" => connection.host,
        identity => format!("{identity} on {}", connection.host),
    };
    Available {
        id: connection.id,
        service: connection.service,
        label,
        identity: connection.identity,
    }
}

/// The connections of `state`, opened once per process on the first call that needs them.
pub fn connections(state: &StateDir) -> Arc<dyn Connections> {
    let mut hubs = HUBS.lock().unwrap_or_else(PoisonError::into_inner);
    let hub = hubs.entry(state.path().to_path_buf()).or_insert_with(|| {
        Arc::new(HubConnections(Hub::open(
            state.clone(),
            Http::standard(default_transport()),
        )))
    });
    Arc::clone(hub) as Arc<dyn Connections>
}

/// Applies `[apps]`, the global `[agent.shell_env]`, the transport requests go out on, the
/// global `[decisions]`, model policy and tool lists, for calls that start from now.
pub fn configure(
    config: AppsConfig,
    shell_env: ShellEnvConfig,
    transport: Option<Arc<dyn AppTransport>>,
    decisions: DecisionsConfig,
    models: ModelAccess,
    tools: ToolLists,
) {
    *SETTINGS.write().unwrap_or_else(PoisonError::into_inner) = Settings {
        config,
        shell_env,
        transport,
        decisions,
        models,
        tools,
    };
}

/// The host of a call of `app` no agent makes, from the web UI or a trigger. The app's own space
/// limits it and pays for it. No session is behind the call, so it looks a secret up in what the
/// agents of that space receive, then in this process's environment. Blocks.
pub fn home_host(
    state: &StateDir,
    app: &str,
    cancel: CancelToken,
) -> Result<AgentAppHost, Refusal> {
    let space = SpaceContext::enter_home(state, ItemKind::App, app)?;
    let secrets = SecretSources {
        session: None,
        shell_env: SpaceShellEnv::of(&shell_env(), &space),
    };
    let host = AgentAppHost::new(space, secrets, Some(connections(state)), cancel);
    Ok(host.serving_in(Some(state.clone())))
}

/// What an app is told of a call that the limits it runs under refuse.
pub fn refused(refusal: Refusal) -> HostFailure {
    HostFailure::new(FailureKind::Refused, refusal.to_string())
}

fn settings() -> Settings {
    SETTINGS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// The global `[agent.shell_env]`.
pub(crate) fn shell_env() -> ShellEnvConfig {
    settings().shell_env
}

/// The limits `config` sets on one call, the rest at their defaults.
pub fn limits(config: &AppsConfig) -> AppLimits {
    AppLimits {
        wall_time: Duration::from_secs(config.wall_time_secs.into()),
        memory_bytes: usize::try_from(config.memory_bytes()).unwrap_or(usize::MAX),
        host_calls: config.host_calls,
        state_bytes: config.state_bytes(),
        ..AppLimits::default()
    }
}

/// How `[apps]` bounds the runs of triggers, the rest at their defaults.
pub fn trigger_policy() -> TriggerPolicy {
    let config = settings().config;
    TriggerPolicy::new(config.trigger_catch_up, config.trigger_runs_per_hour)
}

/// The invocation service of `state`, opened once per process and again when `[apps]` changes
/// its limits.
pub fn shared(state: &StateDir) -> Result<Arc<Apps>, OpenError> {
    let limits = limits(&settings().config);
    let mut shared = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
    let key = state.path().to_path_buf();
    if let Some(apps) = shared.get(&key).filter(|apps| *apps.limits() == limits) {
        return Ok(Arc::clone(apps));
    }
    let database = Arc::new(Mutex::new(SessionDatabase::open_state(state)?));
    let apps = Arc::new(Apps::new(state, database, limits)?);
    shared.insert(key, Arc::clone(&apps));
    Ok(apps)
}

/// Drops the cache's hold on the database at shutdown. Calls still running
/// keep their own share until they finish.
pub fn release(state: &StateDir) {
    SHARED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(state.path());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_config_keeps_the_engines_default_limits() {
        assert_eq!(limits(&AppsConfig::default()), AppLimits::default());
    }
}
