//! The MCP servers apps reach: one pool per state directory of the user's own servers, the
//! global mcp.toml's and the ones the managing hub lends, never a project's. Each server starts
//! alone on the first call that needs it and stops after [`IDLE_SHUTDOWN`] without one, and one
//! whose definition changed starts again on its next call. At most [`MAX_LIVE`] run at once: a
//! server that needs a place stops the one idle longest, and fails while every one is busy.
//! Calls answer no elicitation, and sign in only with the tokens the user stored: a server that
//! needs a sign-in fails until the user signs in on the MCP page.

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use caudra_apps::bindings::{McpServer, McpTool};
use caudra_apps::{FailureKind, HostFailure, McpAnswer, McpCall, McpCause, McpFailure};
use caudra_storage::StateDir;
use futures_lite::future;
use serde_json::Value;
use smol::Timer;
use tracing::{info, warn};

use crate::cancel::CancelToken;
use crate::mcp::call::CallScope;
use crate::mcp::config::{McpConfig, McpServerStatus, load_user_config};
#[cfg(debug_assertions)]
use crate::mcp::config::{McpConfigSource, RawServerConfig, RawStdioFields, RawTransport};
use crate::mcp::error::McpError;
use crate::mcp::protocol::INVALID_PARAMS;
#[cfg(debug_assertions)]
use crate::mcp::stub_server;
use crate::mcp::{McpHandle, SEPARATOR, start_in};
use crate::tools::ToolFailure;

/// How long a server runs without a call before it stops.
pub const IDLE_SHUTDOWN: Duration = Duration::from_secs(5 * 60);
/// The most servers one pool runs at once.
pub const MAX_LIVE: usize = 8;
/// How long a publish waits for a server to start and list its tools.
pub const READY_TIMEOUT: Duration = Duration::from_secs(30);
const SWEEP_EVERY: Duration = Duration::from_secs(60);
/// The command a stub server's definition names; nothing runs it.
#[cfg(debug_assertions)]
const STUB_COMMAND: &str = "stub-mcp";
#[cfg(debug_assertions)]
const STUB_TIMEOUT_MS: u64 = 1_000;

pub const SERVER_REMOVED: &str = "is no longer in your global mcp.toml or hub: add it back on the MCP page, or publish the app again";
pub const SERVER_DISABLED: &str = "is disabled: enable it on the MCP page";
pub const SERVER_CHANGED: &str = "changed since the app was granted it: publish the app again, or call apps.bind to grant it as it is now";
pub const GRANT_CHANGED: &str = "now says it may write, and the app was granted it as a read: publish the app again to grant it as a write";
pub const TOOL_GONE: &str = "is no longer listed by its server";
pub const SIGN_IN: &str = "needs a sign-in: sign in to it on the MCP page";
pub const START_FAILED: &str = "did not start";
pub const NOT_READY: &str = "did not start in time";
pub const POOL_FULL: &str = "MCP servers already run app calls: try again once one finishes";
pub const CANCELLED: &str = "the MCP call was cancelled";
pub const UNKNOWN_OUTCOME: &str = "the call may already have reached the server";

static POOLS: LazyLock<Mutex<HashMap<PathBuf, Arc<McpPool>>>> = LazyLock::new(Mutex::default);

/// When the pool takes now to be, so a test can move it.
pub trait Clock: Send + Sync {
    fn now(&self) -> Instant;
}

struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// Where the pool finds the user's servers, and how it starts one.
pub trait Servers: Send + Sync {
    /// The global mcp.toml's servers and the ones the managing hub lends, read again.
    fn config(&self) -> McpConfig;
    /// A manager of the one server `config` defines.
    fn start(&self, config: McpConfig) -> McpHandle;
}

struct UserServers(StateDir);

impl Servers for UserServers {
    fn config(&self) -> McpConfig {
        let (config, errors) = load_user_config();
        if !errors.is_empty() {
            warn!(%errors, "apps read the MCP config with errors");
        }
        config
    }

    fn start(&self, config: McpConfig) -> McpHandle {
        start_in(config, self.0.clone())
    }
}

/// What the pool sees of a server it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observation {
    pub authority: String,
    pub status: McpServerStatus,
    pub tools: Vec<McpTool>,
    /// Calls running on it now.
    pub calls: usize,
}

/// The servers apps reach, started on demand and stopped when idle.
pub struct McpPool {
    servers: Box<dyn Servers>,
    clock: Box<dyn Clock>,
    live: Mutex<HashMap<String, Live>>,
    generation: AtomicU64,
}

struct Live {
    handle: McpHandle,
    authority: String,
    calls: usize,
    used_at: Instant,
}

/// A call's hold on a running server, given back when dropped.
struct Lease<'a> {
    pool: &'a McpPool,
    server: String,
    authority: String,
    handle: McpHandle,
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        self.pool.release(&self.server, &self.authority);
    }
}

/// The pool of `state`, made once per process, which stops idle servers on its own.
pub fn pool(state: &StateDir) -> Arc<McpPool> {
    let mut pools = POOLS.lock().unwrap_or_else(PoisonError::into_inner);
    let pool = pools.entry(state.path().to_path_buf()).or_insert_with(|| {
        let pool = Arc::new(McpPool::new(
            Box::new(UserServers(state.clone())),
            Box::new(SystemClock),
        ));
        sweep_while_alive(Arc::downgrade(&pool));
        pool
    });
    Arc::clone(pool)
}

fn sweep_while_alive(pool: Weak<McpPool>) {
    smol::spawn(async move {
        loop {
            Timer::after(SWEEP_EVERY).await;
            match pool.upgrade() {
                Some(pool) => pool.sweep(),
                None => break,
            }
        }
    })
    .detach();
}

impl McpPool {
    pub fn new(servers: Box<dyn Servers>, clock: Box<dyn Clock>) -> Self {
        Self {
            servers,
            clock,
            live: Mutex::default(),
            generation: AtomicU64::default(),
        }
    }

    /// The servers it runs by, read again.
    pub fn config(&self) -> McpConfig {
        self.servers.config()
    }

    /// Changes whenever a server starts or stops.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    /// What the pool sees of `server` while it runs it. `None` when it does not; looking
    /// starts nothing.
    pub fn observed(&self, server: &str) -> Option<Observation> {
        let live = lock(&self.live);
        let running = live.get(server)?;
        Some(Observation {
            authority: running.authority.clone(),
            status: status_of(&running.handle),
            tools: tools_of(&running.handle, server),
            calls: running.calls,
        })
    }

    /// `name` as a publish grants it: with the tools it lists once started, or disabled. `None`
    /// when the user has no server of that name. Blocks while the server starts.
    pub fn server(
        &self,
        name: &str,
        cancel: &CancelToken,
    ) -> Result<Option<McpServer>, McpFailure> {
        let config = self.servers.config();
        let Some(authority) = config.authority(name) else {
            return Ok(None);
        };
        if !enabled(&config, name) {
            return Ok(Some(McpServer {
                name: name.to_owned(),
                authority,
                disabled: true,
                tools: Vec::new(),
            }));
        }
        let lease = self.lease(name, &authority, &config)?;
        smol::block_on(within(
            Instant::now() + READY_TIMEOUT,
            cancel,
            ready(&lease),
        ))?;
        Ok(Some(McpServer {
            name: name.to_owned(),
            authority,
            disabled: false,
            tools: tools_of(&lease.handle, name),
        }))
    }

    /// Calls `call.tool` on `call.server` within `call.timeout`, the start included, once the
    /// server is still defined as the binding granted it and still lists the tool as granted.
    /// Blocks.
    pub fn call(&self, call: McpCall, cancel: &CancelToken) -> Result<McpAnswer, McpFailure> {
        let McpCall {
            server,
            authority: granted,
            tool,
            arguments,
            timeout,
            write,
        } = call;
        let deadline = Instant::now() + timeout;
        let config = self.servers.config();
        let server = server.as_str();
        let Some(authority) = config.authority(server) else {
            return Err(refusal(
                FailureKind::Unavailable,
                server,
                SERVER_REMOVED,
                McpCause::ServerRemoved,
            ));
        };
        if !enabled(&config, server) {
            return Err(disabled(server));
        }
        if authority != granted {
            return Err(refusal(
                FailureKind::Refused,
                server,
                SERVER_CHANGED,
                McpCause::ServerChanged,
            ));
        }
        let lease = self.lease(server, &authority, &config)?;
        let arguments = Value::Object(arguments);
        smol::block_on(async {
            within(deadline, cancel, ready(&lease)).await?;
            let bound = lease
                .handle
                .bind_tool(&format!("{server}{SEPARATOR}{tool}"))
                .map_err(|_| {
                    refusal(
                        FailureKind::Unavailable,
                        &tool,
                        TOOL_GONE,
                        McpCause::ToolGone,
                    )
                })?;
            if !write && !bound.annotations().read_only() {
                return Err(refusal(
                    FailureKind::Refused,
                    &tool,
                    GRANT_CHANGED,
                    McpCause::GrantChanged,
                ));
            }
            let scope = CallScope::new(None, None, cancel.clone());
            let timed_out = async {
                Timer::at(deadline).await;
                Err(McpError::Timeout {
                    server: server.to_owned(),
                    timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
                })
            };
            match future::or(bound.call(&arguments, &scope), timed_out).await {
                Ok(output) => Ok(McpAnswer {
                    text: output.model_text(),
                    structured: output.structured_content().cloned(),
                    is_error: output.is_error,
                }),
                Err(error) => Err(call_failure(error, write)),
            }
        })
    }

    /// Stops every server idle for [`IDLE_SHUTDOWN`].
    pub fn sweep(&self) {
        let now = self.clock.now();
        let mut live = lock(&self.live);
        let idle: Vec<String> = live
            .iter()
            .filter(|(_, running)| {
                running.calls == 0
                    && now.saturating_duration_since(running.used_at) >= IDLE_SHUTDOWN
            })
            .map(|(name, _)| name.clone())
            .collect();
        for name in idle {
            info!(server = %name, "stopped an idle MCP server apps started");
            self.stop(&mut live, &name);
        }
    }

    /// A hold on `server` running under `authority`, started or started again for it.
    fn lease(
        &self,
        server: &str,
        authority: &str,
        config: &McpConfig,
    ) -> Result<Lease<'_>, McpFailure> {
        let now = self.clock.now();
        let mut live = lock(&self.live);
        match live.get_mut(server) {
            Some(running) if running.authority == authority => {
                running.calls += 1;
                return Ok(self.leased(server, authority, running.handle.clone()));
            }
            Some(_) => {
                info!(
                    server,
                    "restarting an MCP server apps use: its definition changed"
                );
                self.stop(&mut live, server);
            }
            None => {}
        }
        if live.len() >= MAX_LIVE {
            let idlest = live
                .iter()
                .filter(|(_, running)| running.calls == 0)
                .min_by_key(|(_, running)| running.used_at)
                .map(|(name, _)| name.clone())
                .ok_or_else(|| {
                    McpFailure::from(HostFailure::new(
                        FailureKind::Unavailable,
                        format!("{MAX_LIVE} {POOL_FULL}"),
                    ))
                })?;
            info!(server = %idlest, wanted = server, "stopped the MCP server apps used least recently to start another");
            self.stop(&mut live, &idlest);
        }
        let only = config.only(server).ok_or_else(|| {
            refusal(
                FailureKind::Unavailable,
                server,
                SERVER_REMOVED,
                McpCause::ServerRemoved,
            )
        })?;
        let handle = self.servers.start(only);
        info!(server, "started an MCP server for apps");
        live.insert(
            server.to_owned(),
            Live {
                handle: handle.clone(),
                authority: authority.to_owned(),
                calls: 1,
                used_at: now,
            },
        );
        self.generation.fetch_add(1, Ordering::Relaxed);
        Ok(self.leased(server, authority, handle))
    }

    fn leased(&self, server: &str, authority: &str, handle: McpHandle) -> Lease<'_> {
        Lease {
            pool: self,
            server: server.to_owned(),
            authority: authority.to_owned(),
            handle,
        }
    }

    fn release(&self, server: &str, authority: &str) {
        let now = self.clock.now();
        if let Some(running) = lock(&self.live)
            .get_mut(server)
            .filter(|running| running.authority == authority)
        {
            running.calls = running.calls.saturating_sub(1);
            running.used_at = now;
        }
    }

    fn stop(&self, live: &mut HashMap<String, Live>, server: &str) {
        if let Some(stopped) = live.remove(server) {
            self.generation.fetch_add(1, Ordering::Relaxed);
            smol::spawn(async move { stopped.handle.shutdown().await }).detach();
        }
    }
}

/// Makes `pool` the one [`pool`] answers for `state`, for a test that needs servers it scripts.
#[cfg(debug_assertions)]
pub fn install(state: &StateDir, pool: Arc<McpPool>) {
    lock(&POOLS).insert(state.path().to_path_buf(), pool);
}

/// A pool of the one enabled server `server`, a stub that lists `tools` as `(name, read_only)`
/// and answers every call with `result`.
#[cfg(debug_assertions)]
pub fn stub_pool(server: &str, tools: &[(&str, bool)], result: Value) -> McpPool {
    McpPool::new(
        Box::new(StubServers {
            server: server.to_owned(),
            tools: tools
                .iter()
                .map(|(tool, read_only)| ((*tool).to_owned(), *read_only))
                .collect(),
            result,
        }),
        Box::new(SystemClock),
    )
}

#[cfg(debug_assertions)]
struct StubServers {
    server: String,
    tools: Vec<(String, bool)>,
    result: Value,
}

#[cfg(debug_assertions)]
impl Servers for StubServers {
    fn config(&self) -> McpConfig {
        stdio_config([(self.server.as_str(), STUB_COMMAND, true)])
    }

    fn start(&self, _config: McpConfig) -> McpHandle {
        let tools: Vec<(&str, bool)> = self
            .tools
            .iter()
            .map(|(tool, read_only)| (tool.as_str(), *read_only))
            .collect();
        stub_server(&self.server, &tools, self.result.clone())
    }
}

/// A global config of stdio servers, each `(name, command, enabled)`.
#[cfg(debug_assertions)]
fn stdio_config<'a>(servers: impl IntoIterator<Item = (&'a str, &'a str, bool)>) -> McpConfig {
    let mut config = McpConfig::default();
    for (name, command, enabled) in servers {
        config.mcp.insert(
            name.to_owned(),
            RawServerConfig {
                enabled,
                timeout: STUB_TIMEOUT_MS,
                transport: RawTransport::Stdio(RawStdioFields {
                    command: vec![command.to_owned()],
                    environment: HashMap::new(),
                }),
            },
        );
        config
            .sources
            .insert(name.to_owned(), McpConfigSource::Global);
    }
    config
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn enabled(config: &McpConfig, server: &str) -> bool {
    config.mcp.get(server).is_some_and(|raw| raw.enabled)
}

fn status_of(handle: &McpHandle) -> McpServerStatus {
    handle
        .reader()
        .load()
        .infos
        .first()
        .map_or(McpServerStatus::Connecting, |info| info.status.clone())
}

fn tools_of(handle: &McpHandle, server: &str) -> Vec<McpTool> {
    handle
        .server_tools(server)
        .into_iter()
        .map(|(name, read_only)| McpTool { name, read_only })
        .collect()
}

/// Settles once the leased server connected, or failed to.
async fn ready(lease: &Lease<'_>) -> Result<(), McpFailure> {
    lease.handle.ready().await;
    let server = lease.server.as_str();
    match status_of(&lease.handle) {
        McpServerStatus::Running => Ok(()),
        McpServerStatus::NeedsAuth { .. } => Err(refusal(
            FailureKind::Refused,
            server,
            SIGN_IN,
            McpCause::SignIn,
        )),
        McpServerStatus::Refused => Err(HostFailure::new(
            FailureKind::Refused,
            McpError::Refused {
                server: server.to_owned(),
            }
            .to_string(),
        )
        .into()),
        McpServerStatus::Disabled => Err(disabled(server)),
        McpServerStatus::Failed(reason) => Err(McpFailure::new(
            HostFailure::new(
                FailureKind::Unavailable,
                format!("{server} {START_FAILED}: {reason}"),
            ),
            McpCause::StartFailed,
        )),
        McpServerStatus::Connecting | McpServerStatus::AwaitingTrust => Err(refusal(
            FailureKind::Unavailable,
            server,
            START_FAILED,
            McpCause::StartFailed,
        )),
    }
}

/// `work`, unless `deadline` passes or `cancel` fires first.
async fn within<T>(
    deadline: Instant,
    cancel: &CancelToken,
    work: impl Future<Output = Result<T, McpFailure>>,
) -> Result<T, McpFailure> {
    let timed_out = async {
        Timer::at(deadline).await;
        Err(McpFailure::new(
            HostFailure::new(FailureKind::Timeout, NOT_READY),
            McpCause::StartFailed,
        ))
    };
    let cancelled = async {
        cancel.cancelled().await;
        Err(HostFailure::new(FailureKind::Unavailable, CANCELLED).into())
    };
    future::or(work, future::or(cancelled, timed_out)).await
}

fn refusal(kind: FailureKind, subject: &str, reason: &str, cause: McpCause) -> McpFailure {
    McpFailure::new(HostFailure::new(kind, format!("{subject} {reason}")), cause)
}

fn disabled(server: &str) -> McpFailure {
    refusal(
        FailureKind::Unavailable,
        server,
        SERVER_DISABLED,
        McpCause::ServerDisabled,
    )
}

/// What a call that `error` ended comes to. A write the server may have taken before the call
/// gave up on it has an unknown outcome.
fn call_failure(error: McpError, write: bool) -> McpFailure {
    let message = error.to_string();
    let failed = |kind| HostFailure::new(kind, message.clone());
    match error {
        McpError::Timeout { .. }
        | McpError::Cancelled { .. }
        | McpError::ConnectionLost { .. }
        | McpError::ServerDied { .. }
            if write =>
        {
            HostFailure::new(
                FailureKind::UnknownOutcome,
                format!("{message}: {UNKNOWN_OUTCOME}"),
            )
            .into()
        }
        McpError::ConnectionLost { .. }
        | McpError::ServerDied { .. }
        | McpError::WriteFailed { .. } => failed(FailureKind::Transport).into(),
        McpError::RpcError {
            code: INVALID_PARAMS,
            ..
        } => failed(FailureKind::InvalidArgument).into(),
        McpError::UnknownTool { .. } => {
            McpFailure::new(failed(FailureKind::Unavailable), McpCause::ToolGone)
        }
        McpError::OAuthRequired { .. }
        | McpError::HubSignedOut { .. }
        | McpError::HubUnlent { .. } => {
            McpFailure::new(failed(FailureKind::Refused), McpCause::SignIn)
        }
        error => failed(match error.failure() {
            ToolFailure::Timeout => FailureKind::Timeout,
            ToolFailure::Denied => FailureKind::Refused,
            _ => FailureKind::Unavailable,
        })
        .into(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::atomic::AtomicUsize;

    use serde_json::json;
    use test_case::test_case;

    use super::*;

    const LINEAR: &str = "linear";
    const GITHUB: &str = "github";
    const MISSING: &str = "missing";
    const LIST: &str = "list_issues";
    const CREATE: &str = "create_issue";
    const UNLISTED: &str = "delete_issue";
    const ANSWER: &str = "PROJ-1 Fix reconnect";
    const COUNT: u64 = 1;
    const TIMEOUT: Duration = Duration::from_secs(5);
    const COMMAND: &str = "linear-mcp";
    const OTHER_COMMAND: &str = "linear-mcp-v2";

    struct FakeServers {
        defined: Mutex<BTreeMap<String, (String, bool)>>,
        started: AtomicUsize,
    }

    impl FakeServers {
        fn new(names: &[&str]) -> Arc<Self> {
            Arc::new(Self {
                defined: Mutex::new(
                    names
                        .iter()
                        .map(|name| ((*name).to_owned(), (COMMAND.to_owned(), true)))
                        .collect(),
                ),
                started: AtomicUsize::default(),
            })
        }

        fn define(&self, name: &str, command: &str, enabled: bool) {
            lock(&self.defined).insert(name.to_owned(), (command.to_owned(), enabled));
        }

        fn remove(&self, name: &str) {
            lock(&self.defined).remove(name);
        }

        fn started(&self) -> usize {
            self.started.load(Ordering::Relaxed)
        }
    }

    impl Servers for Arc<FakeServers> {
        fn config(&self) -> McpConfig {
            stdio_config(
                lock(&self.defined)
                    .iter()
                    .map(|(name, (command, enabled))| (name.as_str(), command.as_str(), *enabled)),
            )
        }

        fn start(&self, config: McpConfig) -> McpHandle {
            self.started.fetch_add(1, Ordering::Relaxed);
            let name = config.mcp.keys().next().cloned().unwrap_or_default();
            stub_server(
                &name,
                &[(LIST, true), (CREATE, false)],
                json!({
                    "content": [{ "type": "text", "text": ANSWER }],
                    "structuredContent": { "count": COUNT },
                }),
            )
        }
    }

    struct ManualClock(Mutex<Instant>);

    impl Clock for Arc<ManualClock> {
        fn now(&self) -> Instant {
            *lock(&self.0)
        }
    }

    impl ManualClock {
        fn advance(&self, by: Duration) {
            *lock(&self.0) += by;
        }
    }

    struct Rig {
        servers: Arc<FakeServers>,
        clock: Arc<ManualClock>,
        pool: McpPool,
    }

    fn rig(names: &[&str]) -> Rig {
        let servers = FakeServers::new(names);
        let clock = Arc::new(ManualClock(Mutex::new(Instant::now())));
        let pool = McpPool::new(Box::new(Arc::clone(&servers)), Box::new(Arc::clone(&clock)));
        Rig {
            servers,
            clock,
            pool,
        }
    }

    fn authority(rig: &Rig, server: &str) -> String {
        rig.servers.config().authority(server).unwrap()
    }

    fn call(rig: &Rig, server: &str, tool: &str, write: bool) -> Result<McpAnswer, McpFailure> {
        rig.pool.call(
            McpCall {
                server: server.to_owned(),
                authority: authority(rig, server),
                tool: tool.to_owned(),
                arguments: serde_json::Map::new(),
                timeout: TIMEOUT,
                write,
            },
            &CancelToken::none(),
        )
    }

    #[test]
    fn a_call_starts_the_server_once_and_answers_through_it() {
        let rig = rig(&[LINEAR]);

        let answer = call(&rig, LINEAR, LIST, false).unwrap();
        call(&rig, LINEAR, LIST, false).unwrap();

        assert_eq!(
            answer,
            McpAnswer {
                text: ANSWER.to_owned(),
                structured: Some(json!({ "count": COUNT })),
                is_error: false,
            }
        );
        assert_eq!(rig.servers.started(), 1);
        assert_eq!(rig.pool.observed(LINEAR).unwrap().calls, 0);
    }

    #[test]
    fn looking_at_a_server_starts_nothing() {
        let rig = rig(&[LINEAR]);

        assert_eq!(rig.pool.observed(LINEAR), None);
        assert_eq!((rig.servers.started(), rig.pool.generation()), (0, 0));
    }

    #[test]
    fn a_server_idle_past_the_limit_stops() {
        let rig = rig(&[LINEAR]);
        call(&rig, LINEAR, LIST, false).unwrap();
        let started = rig.pool.generation();

        rig.clock.advance(IDLE_SHUTDOWN - Duration::from_secs(1));
        rig.pool.sweep();
        assert!(rig.pool.observed(LINEAR).is_some());

        rig.clock.advance(Duration::from_secs(1));
        rig.pool.sweep();
        assert_eq!(rig.pool.observed(LINEAR), None);
        assert!(rig.pool.generation() > started);
    }

    #[test]
    fn a_changed_definition_restarts_the_server_under_its_new_authority() {
        let rig = rig(&[LINEAR]);
        call(&rig, LINEAR, LIST, false).unwrap();
        let granted = authority(&rig, LINEAR);

        rig.servers.define(LINEAR, OTHER_COMMAND, true);
        let stale = rig.pool.call(
            McpCall {
                server: LINEAR.to_owned(),
                authority: granted,
                tool: LIST.to_owned(),
                arguments: serde_json::Map::new(),
                timeout: TIMEOUT,
                write: false,
            },
            &CancelToken::none(),
        );
        assert_eq!(stale.unwrap_err().cause, Some(McpCause::ServerChanged));

        call(&rig, LINEAR, LIST, false).unwrap();
        assert_eq!(rig.servers.started(), 2);
        assert_eq!(
            rig.pool.observed(LINEAR).unwrap().authority,
            authority(&rig, LINEAR)
        );
    }

    #[test]
    fn a_full_pool_stops_the_server_idle_longest_and_refuses_while_all_are_busy() {
        let names: Vec<String> = (0..=MAX_LIVE)
            .map(|index| format!("server-{index}"))
            .collect();
        let named: Vec<&str> = names.iter().map(String::as_str).collect();
        let rig = rig(&named);
        for name in &named[..MAX_LIVE] {
            call(&rig, name, LIST, false).unwrap();
            rig.clock.advance(Duration::from_secs(1));
        }

        call(&rig, named[MAX_LIVE], LIST, false).unwrap();
        assert_eq!(rig.pool.observed(named[0]), None);
        assert!(rig.pool.observed(named[1]).is_some());

        let config = rig.servers.config();
        let held: Vec<Lease<'_>> = named[1..]
            .iter()
            .map(|name| {
                rig.pool
                    .lease(name, &config.authority(name).unwrap(), &config)
                    .unwrap()
            })
            .collect();
        let full = rig
            .pool
            .lease(named[0], &config.authority(named[0]).unwrap(), &config)
            .err()
            .unwrap();
        assert_eq!(full.failure.kind, FailureKind::Unavailable);
        assert!(full.failure.message.ends_with(POOL_FULL));
        drop(held);
    }

    #[test_case(LIST, false, true, None ; "a_read")]
    #[test_case(CREATE, true, true, None ; "a_write_granted_as_one")]
    #[test_case(CREATE, false, true, Some(McpCause::GrantChanged) ; "a_write_granted_as_a_read")]
    #[test_case(UNLISTED, false, true, Some(McpCause::ToolGone) ; "an_unlisted_tool")]
    #[test_case(LIST, false, false, Some(McpCause::ServerDisabled) ; "a_disabled_server")]
    fn a_call_reaches_only_what_the_grant_still_holds(
        tool: &str,
        write: bool,
        enabled: bool,
        refused: Option<McpCause>,
    ) {
        let rig = rig(&[LINEAR]);
        rig.servers.define(LINEAR, COMMAND, enabled);

        let called = call(&rig, LINEAR, tool, write);

        assert_eq!(called.err().and_then(|failure| failure.cause), refused);
    }

    #[test]
    fn a_removed_server_is_refused_without_starting() {
        let rig = rig(&[LINEAR]);
        let granted = authority(&rig, LINEAR);
        rig.servers.remove(LINEAR);

        let removed = rig
            .pool
            .call(
                McpCall {
                    server: LINEAR.to_owned(),
                    authority: granted,
                    tool: LIST.to_owned(),
                    arguments: serde_json::Map::new(),
                    timeout: TIMEOUT,
                    write: false,
                },
                &CancelToken::none(),
            )
            .unwrap_err();

        assert_eq!(removed.cause, Some(McpCause::ServerRemoved));
        assert_eq!(rig.servers.started(), 0);
    }

    #[test]
    fn a_publish_lists_the_tools_and_marks_a_disabled_server_without_starting_it() {
        let rig = rig(&[LINEAR]);

        let listed = rig
            .pool
            .server(LINEAR, &CancelToken::none())
            .unwrap()
            .unwrap();
        assert_eq!(
            listed.tools,
            [
                McpTool {
                    name: CREATE.to_owned(),
                    read_only: false
                },
                McpTool {
                    name: LIST.to_owned(),
                    read_only: true
                },
            ]
        );

        rig.servers.define(GITHUB, COMMAND, false);
        let disabled = rig
            .pool
            .server(GITHUB, &CancelToken::none())
            .unwrap()
            .unwrap();
        assert!(disabled.disabled);
        assert_eq!(rig.servers.started(), 1);
        assert_eq!(
            rig.pool.server(MISSING, &CancelToken::none()).unwrap(),
            None
        );
    }

    #[test_case(McpError::Timeout { server: LINEAR.to_owned(), timeout_ms: 1 }, true => (FailureKind::UnknownOutcome, None) ; "a_write_that_timed_out")]
    #[test_case(McpError::Timeout { server: LINEAR.to_owned(), timeout_ms: 1 }, false => (FailureKind::Timeout, None) ; "a_read_that_timed_out")]
    #[test_case(McpError::OAuthRequired { server: LINEAR.to_owned() }, false => (FailureKind::Refused, Some(McpCause::SignIn)) ; "a_sign_in")]
    #[test_case(McpError::Refused { server: LINEAR.to_owned() }, false => (FailureKind::Refused, None) ; "refused_after_a_fresh_token")]
    fn a_failed_call_says_what_it_came_to(
        error: McpError,
        write: bool,
    ) -> (FailureKind, Option<McpCause>) {
        let failure = call_failure(error, write);
        (failure.failure.kind, failure.cause)
    }
}
