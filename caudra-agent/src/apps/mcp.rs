//! The MCP servers apps reach: one pool per state directory of the user's own servers, the
//! global mcp.toml's and the ones the managing hub lends, never a project's. Each server starts
//! alone on the first call that needs it, in the user's home directory, and stops after
//! [`IDLE_SHUTDOWN`] without one. One whose definition changed starts again on its next call,
//! while calls that still run on the old one finish there before it stops. At most [`MAX_LIVE`]
//! run at once: a server that needs a place stops the one idle longest, and fails while every
//! one is busy. Calls answer no elicitation, and sign in only with the tokens the user stored: a
//! server that needs a sign-in fails until the user signs in on the MCP page.
//!
//! Apps reach no tool the user keeps from every agent: the global `disabled_tools` and
//! `allowed_tools`, and a global deny rule naming the tool or its server. The limits of the space
//! an app runs in hold as well: a server they block does not start for it. A tool counts as a read
//! only when a server Caudra recognises says so, or the user vouched for it in /permissions. What
//! a server answers or fails with never shows the values its definition sends it.

use std::collections::HashMap;
use std::env;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use caudra_apps::bindings::{McpServer, McpTool};
use caudra_apps::{
    FailureKind, HostFailure, McpAnswer, McpCall, McpCause, McpFailure, Redactor, Secret,
};
use caudra_config::limits::LimitPart;
use caudra_config::spaces::SpaceContext;
use caudra_config::{Effect, PermissionsConfig, ToolKey, load_global_permissions};
use caudra_storage::StateDir;
use futures_lite::future;
use serde_json::Value;
use smol::Timer;
use tracing::{info, warn};

use super::{ToolLists, refused};
use crate::cancel::CancelToken;
use crate::code::gateway::guard_name;
use crate::code::names::MCP_MODULE;
use crate::mcp::call::CallScope;
use crate::mcp::config::{McpConfig, McpServerStatus, RawTransport, load_user_config};
#[cfg(debug_assertions)]
use crate::mcp::config::{McpConfigSource, RawServerConfig, RawStdioFields};
use crate::mcp::error::McpError;
#[cfg(debug_assertions)]
use crate::mcp::kind::HOME_ASSISTANT_NAME;
use crate::mcp::protocol::INVALID_PARAMS;
#[cfg(debug_assertions)]
use crate::mcp::stub_server;
use crate::mcp::{McpHandle, SEPARATOR, config_disables, config_disallows, start_in};
use crate::permissions::{
    PermissionManager, PermissionRequest, check_limits, mcp_permission_intent,
};
use crate::tools::ToolFailure;

/// How long a server runs without a call before it stops.
pub const IDLE_SHUTDOWN: Duration = Duration::from_secs(5 * 60);
/// The most servers one pool runs at once.
pub const MAX_LIVE: usize = 8;
/// How long a publish, bind or rollback waits for every server it binds to list its tools.
pub const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(30);
const SWEEP_EVERY: Duration = Duration::from_secs(60);
/// The fewest characters a value of a server's definition has to be hidden from what it answers;
/// shorter ones, such as `readonly`, are settings rather than secrets.
const MIN_SECRET_CHARS: usize = 12;
/// What hides a value of a server's definition in what it answers.
const DEFINITION_SECRET: &str = "mcp-config";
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
pub const AWAITING_TRUST: &str = "waits for you to trust it: trust it on the MCP page";
pub const STILL_CONNECTING: &str = "was still connecting";
pub const NOT_READY: &str = "did not start and list its tools in time";
pub const DISCOVERY_SLOW: &str = "did not list its tools within the 30 s a publish, bind or rollback waits for its MCP servers: try again once it starts";
pub const POOL_FULL: &str = "MCP servers already run app calls: try again once one finishes";
pub const CANCELLED: &str = "the MCP call was cancelled";
pub const UNKNOWN_OUTCOME: &str = "the call may already have reached the server";
pub const TOOL_DISABLED: &str =
    "is in your global disabled_tools, which keeps it from every agent and app";
pub const TOOL_NOT_ALLOWED: &str =
    "is not in your global allowed_tools, which keeps it from every agent and app";
pub const TOOL_DENIED: &str =
    "is denied by a rule of your global permissions, which keeps it from every agent and app";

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

/// The user's MCP config as one read found it.
pub struct ReadConfig {
    pub config: McpConfig,
    /// Every file of it read. When one did not, a server missing from it may be one that file
    /// defines.
    pub complete: bool,
}

/// Where the pool finds the user's servers, how it starts one, and what the user holds every
/// agent's MCP calls to.
pub trait Servers: Send + Sync {
    /// The global mcp.toml's servers and the ones the managing hub lends, read again.
    fn read(&self) -> ReadConfig;
    /// A manager of the one server `config` defines.
    fn start(&self, config: McpConfig) -> McpHandle;
    /// The user's global tool lists, deny rules and read-only vouches, read again.
    fn policy(&self) -> ToolPolicy;
}

struct UserServers(StateDir);

impl Servers for UserServers {
    fn read(&self) -> ReadConfig {
        let (config, errors) = load_user_config();
        if !errors.is_empty() {
            warn!(%errors, "apps read the MCP config with errors");
        }
        ReadConfig {
            config,
            complete: errors.is_empty(),
        }
    }

    fn start(&self, config: McpConfig) -> McpHandle {
        let home = env::home_dir().unwrap_or_else(|| self.0.path().to_path_buf());
        start_in(started_in(config, &home), self.0.clone())
    }

    fn policy(&self) -> ToolPolicy {
        ToolPolicy::new(
            super::settings().tools,
            load_global_permissions(),
            Some(self.0.clone()),
        )
    }
}

/// `config` set to start its stdio servers in `dir`, whatever directory the process runs in, a
/// command named by a relative path found there.
fn started_in(mut config: McpConfig, dir: &Path) -> McpConfig {
    for raw in config.mcp.values_mut() {
        if let RawTransport::Stdio(stdio) = &mut raw.transport
            && let Some(program) = stdio.command.first_mut()
            && Path::new(program.as_str()).components().count() > 1
            && Path::new(program.as_str()).is_relative()
        {
            *program = dir.join(program.as_str()).display().to_string();
        }
    }
    config.cwd = Some(dir.to_path_buf());
    config
}

/// What the user's global config holds every agent's MCP calls to.
#[derive(Default)]
pub struct ToolPolicy {
    lists: ToolLists,
    /// The MCP tools and servers a global deny rule without a scope names.
    denied: Vec<ToolKey>,
    /// Answers for the read-only vouches approved in /permissions; `None` counts none.
    vouches: Option<PermissionManager>,
}

impl ToolPolicy {
    /// The policy of `lists` and `rules`, counting the vouches approved in `state`.
    pub fn new(lists: ToolLists, rules: PermissionsConfig, state: Option<StateDir>) -> Self {
        let denied = rules
            .rules
            .iter()
            .filter(|rule| {
                rule.effect == Effect::Deny && rule.scope.is_none() && rule.tool.is_mcp()
            })
            .map(|rule| rule.tool.clone())
            .collect();
        Self {
            lists,
            denied,
            vouches: state.map(|state| {
                PermissionManager::new_persistent_in(rules, PathBuf::new(), Arc::default(), state)
            }),
        }
    }

    /// Why the user keeps `tool` of `server` from every agent, if they do.
    pub fn refusal(&self, server: &str, tool: &str) -> Option<&'static str> {
        let qualified = format!("{server}{SEPARATOR}{tool}");
        if config_disables(&self.lists.disabled, &qualified) {
            return Some(TOOL_DISABLED);
        }
        if config_disallows(&self.lists.allowed, &qualified) {
            return Some(TOOL_NOT_ALLOWED);
        }
        self.denied
            .iter()
            .any(|denied| match denied {
                ToolKey::McpServer { server: named } => **named == *server,
                ToolKey::McpTool {
                    server: named,
                    tool: named_tool,
                } => **named == *server && **named_tool == *tool,
                _ => false,
            })
            .then_some(TOOL_DENIED)
    }

    fn vouches_read_only(&self, server: &str, tool: &str, authority: &str) -> bool {
        self.vouches
            .as_ref()
            .is_some_and(|vouches| vouches.vouches_mcp_read_only(server, tool, authority))
    }

    /// `server`'s listing under `authority` as apps may be granted it: a tool counts as a read
    /// when its server is trusted to say so or the user vouched for it, and one the user keeps
    /// from every agent says why.
    fn granted(&self, server: &str, authority: &str, listed: &[(String, bool)]) -> Vec<McpTool> {
        listed
            .iter()
            .map(|(name, read_only)| McpTool {
                name: name.clone(),
                read_only: *read_only || self.vouches_read_only(server, name, authority),
                refused: self.refusal(server, name).map(str::to_owned),
            })
            .collect()
    }
}

/// What the pool sees of a server, running now or before it last stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observation {
    pub authority: String,
    pub status: McpServerStatus,
    pub tools: Vec<McpTool>,
    /// Calls running on it now.
    pub calls: usize,
}

/// What the pool saw of a server, before the user's policy weighs its tools.
#[derive(Debug, Clone)]
struct Seen {
    authority: String,
    status: McpServerStatus,
    /// `(name, a trusted server says it only reads)`.
    tools: Vec<(String, bool)>,
}

impl Seen {
    /// Whether it says how the server is for good: running with its tools, or failed.
    fn definitive(&self) -> bool {
        !matches!(
            self.status,
            McpServerStatus::Connecting
                | McpServerStatus::AwaitingTrust
                | McpServerStatus::Disabled
        )
    }
}

/// The servers apps reach, started on demand and stopped when idle.
pub struct McpPool {
    servers: Box<dyn Servers>,
    clock: Box<dyn Clock>,
    running: Mutex<Running>,
    instances: AtomicU64,
    generation: AtomicU64,
}

#[derive(Default)]
struct Running {
    live: HashMap<String, Live>,
    /// Instances a changed definition replaced while calls still ran on them, by instance: each
    /// stops once its last call ends.
    retired: HashMap<u64, Live>,
    /// What the pool last saw of each server for good, which outlasts the instance it saw it of
    /// until another instance says otherwise or the server runs under another authority.
    retained: HashMap<String, Seen>,
}

struct Live {
    instance: u64,
    handle: McpHandle,
    authority: String,
    calls: usize,
    used_at: Instant,
}

/// A call's hold on one running instance of a server, given back when dropped.
struct Lease<'a> {
    pool: &'a McpPool,
    server: String,
    instance: u64,
    handle: McpHandle,
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        self.pool.release(&self.server, self.instance);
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
            running: Mutex::default(),
            instances: AtomicU64::default(),
            generation: AtomicU64::default(),
        }
    }

    /// The servers it runs by, read again.
    pub fn config(&self) -> McpConfig {
        self.servers.read().config
    }

    /// The servers it runs by, read again, with whether every file of them read.
    pub fn read(&self) -> ReadConfig {
        self.servers.read()
    }

    /// Changes whenever a server starts or stops.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    /// What the pool sees of `server` while it runs it, or last saw of it for good before it
    /// stopped. `None` when it saw nothing; looking starts nothing.
    pub fn observed(&self, server: &str) -> Option<Observation> {
        let (seen, calls) = self.seen(server)?;
        let policy = self.servers.policy();
        Some(Observation {
            tools: policy.granted(server, &seen.authority, &seen.tools),
            authority: seen.authority,
            status: seen.status,
            calls,
        })
    }

    /// What the pool sees of `server` and the calls running on it: the running instance once it
    /// settled, else what it retained under the same authority.
    fn seen(&self, server: &str) -> Option<(Seen, usize)> {
        let mut running = lock(&self.running);
        let Some(live) = running.live.get(server) else {
            return running.retained.get(server).cloned().map(|seen| (seen, 0));
        };
        let calls = live.calls;
        let seen = Seen {
            authority: live.authority.clone(),
            status: status_of(&live.handle),
            tools: listed(&live.handle, server),
        };
        if seen.definitive() {
            running.retained.insert(server.to_owned(), seen.clone());
            return Some((seen, calls));
        }
        let retained = running
            .retained
            .get(server)
            .filter(|retained| retained.authority == seen.authority)
            .cloned();
        Some((retained.unwrap_or(seen), calls))
    }

    /// `name` as a publish, bind or rollback in `space` grants it: with the tools it lists, or
    /// disabled. `None` when the user has no server of that name. A listing the pool saw under
    /// the same authority serves; otherwise it starts the server, and blocks until it lists its
    /// tools, `deadline` passes or `cancel` fires.
    pub fn server(
        &self,
        space: &SpaceContext,
        name: &str,
        deadline: Instant,
        cancel: &CancelToken,
    ) -> Result<Option<McpServer>, McpFailure> {
        space.check(LimitPart::McpServer, name).map_err(refused)?;
        let ReadConfig { config, .. } = self.servers.read();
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
        let policy = self.servers.policy();
        let listing = |tools: &[(String, bool)]| {
            Some(McpServer {
                name: name.to_owned(),
                authority: authority.clone(),
                disabled: false,
                tools: policy.granted(name, &authority, tools),
            })
        };
        if let Some((seen, _)) = self.seen(name).filter(|(seen, _)| {
            seen.authority == authority && seen.status == McpServerStatus::Running
        }) {
            return Ok(listing(&seen.tools));
        }
        let redactor = redactor(&config, name);
        let lease = self
            .lease(name, &authority, &config)
            .map_err(|failure| redacted(&redactor, failure))?;
        smol::block_on(within(
            name,
            deadline,
            DISCOVERY_SLOW,
            cancel,
            ready(&lease),
        ))
        .map_err(|failure| redacted(&redactor, failure))?;
        Ok(listing(&listed(&lease.handle, name)))
    }

    /// Calls `call.tool` on `call.server` within `call.timeout`, the start included, once
    /// `space` allows it, the server is still defined as the binding granted it, still lists the
    /// tool as granted, and the user keeps it from no agent. Blocks.
    pub fn call(
        &self,
        space: &SpaceContext,
        call: McpCall,
        cancel: &CancelToken,
    ) -> Result<McpAnswer, McpFailure> {
        let McpCall {
            server,
            authority: granted,
            tool,
            arguments,
            timeout,
            write,
        } = call;
        let deadline = Instant::now() + timeout;
        let limited = guard_name(MCP_MODULE, &server, &tool);
        space.check(LimitPart::Tool, &limited).map_err(refused)?;
        let arguments = Value::Object(arguments);
        check_blocked(space, &server, &tool, &arguments)?;
        let ReadConfig { config, .. } = self.servers.read();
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
        let policy = self.servers.policy();
        if let Some(reason) = policy.refusal(server, &tool) {
            return Err(refusal(
                FailureKind::Refused,
                &format!("{server}{SEPARATOR}{tool}"),
                reason,
                McpCause::Refused,
            ));
        }
        let redactor = redactor(&config, server);
        let lease = self
            .lease(server, &authority, &config)
            .map_err(|failure| redacted(&redactor, failure))?;
        let answered = smol::block_on(async {
            within(server, deadline, NOT_READY, cancel, ready(&lease)).await?;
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
            if !write && !bound.read_only() && !policy.vouches_read_only(server, &tool, &authority)
            {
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
                Err(error) => Err(dispatched_failure(error, write)),
            }
        });
        match answered {
            Ok(answer) => Ok(McpAnswer {
                text: redactor.text(&answer.text),
                structured: answer.structured.map(|value| redactor.value(value)),
                is_error: answer.is_error,
            }),
            Err(failure) => Err(redacted(&redactor, failure)),
        }
    }

    /// Stops every server idle for [`IDLE_SHUTDOWN`].
    pub fn sweep(&self) {
        let now = self.clock.now();
        let mut running = lock(&self.running);
        let idle: Vec<String> = running
            .live
            .iter()
            .filter(|(_, live)| {
                live.calls == 0 && now.saturating_duration_since(live.used_at) >= IDLE_SHUTDOWN
            })
            .map(|(name, _)| name.clone())
            .collect();
        for name in idle {
            info!(server = %name, "stopped an idle MCP server apps started");
            self.stop(&mut running, &name);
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
        let mut running = lock(&self.running);
        match running.live.get_mut(server) {
            Some(live) if live.authority == authority => {
                live.calls += 1;
                return Ok(self.leased(server, live.instance, live.handle.clone()));
            }
            Some(_) => {
                info!(
                    server,
                    "restarting an MCP server apps use: its definition changed"
                );
                self.stop(&mut running, server);
            }
            None => {}
        }
        if running.live.len() + running.retired.len() >= MAX_LIVE {
            let idlest = running
                .live
                .iter()
                .filter(|(_, live)| live.calls == 0)
                .min_by_key(|(_, live)| live.used_at)
                .map(|(name, _)| name.clone())
                .ok_or_else(|| {
                    McpFailure::from(HostFailure::new(
                        FailureKind::Unavailable,
                        format!("{MAX_LIVE} {POOL_FULL}"),
                    ))
                })?;
            info!(server = %idlest, wanted = server, "stopped the MCP server apps used least recently to start another");
            self.stop(&mut running, &idlest);
        }
        let only = config.only(server).ok_or_else(|| {
            refusal(
                FailureKind::Unavailable,
                server,
                SERVER_REMOVED,
                McpCause::ServerRemoved,
            )
        })?;
        if running
            .retained
            .get(server)
            .is_some_and(|retained| retained.authority != authority)
        {
            running.retained.remove(server);
        }
        let handle = self.servers.start(only);
        let instance = self.instances.fetch_add(1, Ordering::Relaxed);
        info!(server, instance, "started an MCP server for apps");
        running.live.insert(
            server.to_owned(),
            Live {
                instance,
                handle: handle.clone(),
                authority: authority.to_owned(),
                calls: 1,
                used_at: now,
            },
        );
        self.generation.fetch_add(1, Ordering::Relaxed);
        Ok(self.leased(server, instance, handle))
    }

    fn leased(&self, server: &str, instance: u64, handle: McpHandle) -> Lease<'_> {
        Lease {
            pool: self,
            server: server.to_owned(),
            instance,
            handle,
        }
    }

    /// Gives back a call's hold on `instance` of `server`, stopping it when it was retired and
    /// this was its last call.
    fn release(&self, server: &str, instance: u64) {
        let now = self.clock.now();
        let mut running = lock(&self.running);
        if let Some(live) = running
            .live
            .get_mut(server)
            .filter(|live| live.instance == instance)
        {
            live.calls = live.calls.saturating_sub(1);
            live.used_at = now;
            return;
        }
        let Some(retired) = running.retired.get_mut(&instance) else {
            return;
        };
        retired.calls = retired.calls.saturating_sub(1);
        if retired.calls == 0
            && let Some(retired) = running.retired.remove(&instance)
        {
            info!(
                server,
                instance, "stopped a replaced MCP server apps used once its last call ended"
            );
            self.shut_down(retired);
        }
    }

    /// Takes `server` out of the running ones, keeping what it showed for good. It stops now
    /// unless calls still run on it, which it serves until the last ends.
    fn stop(&self, running: &mut Running, server: &str) {
        let Some(stopped) = running.live.remove(server) else {
            return;
        };
        let seen = Seen {
            authority: stopped.authority.clone(),
            status: status_of(&stopped.handle),
            tools: listed(&stopped.handle, server),
        };
        if seen.definitive() {
            running.retained.insert(server.to_owned(), seen);
        }
        match stopped.calls {
            0 => self.shut_down(stopped),
            _ => {
                running.retired.insert(stopped.instance, stopped);
            }
        }
    }

    fn shut_down(&self, stopped: Live) {
        self.generation.fetch_add(1, Ordering::Relaxed);
        smol::spawn(async move { stopped.handle.shutdown().await }).detach();
    }
}

/// Makes `pool` the one [`pool`] answers for `state`, for a test that needs servers it scripts.
#[cfg(debug_assertions)]
pub fn install(state: &StateDir, pool: Arc<McpPool>) {
    lock(&POOLS).insert(state.path().to_path_buf(), pool);
}

/// A pool of the one enabled server `server`, a stub Caudra recognises that lists `tools` as
/// `(name, read_only)` and answers every call with `result`.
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
    fn read(&self) -> ReadConfig {
        ReadConfig {
            config: stdio_config([(self.server.as_str(), STUB_COMMAND, true)]),
            complete: true,
        }
    }

    fn start(&self, _config: McpConfig) -> McpHandle {
        let tools: Vec<(&str, bool)> = self
            .tools
            .iter()
            .map(|(tool, read_only)| (tool.as_str(), *read_only))
            .collect();
        stub_server(
            &self.server,
            Some(HOME_ASSISTANT_NAME),
            &tools,
            self.result.clone(),
        )
    }

    fn policy(&self) -> ToolPolicy {
        ToolPolicy::default()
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
                    ..RawStdioFields::default()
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

/// What `handle` lists of `server`: each tool, and whether a server Caudra trusts to say so
/// says it only reads.
fn listed(handle: &McpHandle, server: &str) -> Vec<(String, bool)> {
    handle.server_tools(server)
}

/// What hides the values `server`'s definition sends it, its environment and its headers, the
/// credential after a header's scheme too, from what it answers or fails with.
fn redactor(config: &McpConfig, server: &str) -> Redactor {
    let mut redactor = Redactor::default();
    let values: Vec<&str> = match config.mcp.get(server).map(|raw| &raw.transport) {
        Some(RawTransport::Stdio(stdio)) => {
            stdio.environment.values().map(String::as_str).collect()
        }
        Some(RawTransport::Http(http)) => http
            .headers
            .values()
            .flat_map(|value| {
                let credential = value
                    .split_once(' ')
                    .map(|(_, credential)| credential.trim());
                [Some(value.as_str()), credential].into_iter().flatten()
            })
            .chain(
                http.oauth
                    .iter()
                    .filter_map(|oauth| oauth.client_secret.as_deref()),
            )
            .collect(),
        None => Vec::new(),
    };
    for value in values
        .into_iter()
        .filter(|value| value.chars().count() >= MIN_SECRET_CHARS)
    {
        redactor.add(DEFINITION_SECRET, &Secret::new(value));
    }
    redactor
}

fn redacted(redactor: &Redactor, mut failure: McpFailure) -> McpFailure {
    failure.failure.message = redactor.text(&failure.failure.message);
    failure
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
        McpServerStatus::AwaitingTrust => Err(refusal(
            FailureKind::Refused,
            server,
            AWAITING_TRUST,
            McpCause::StartFailed,
        )),
        McpServerStatus::Connecting => Err(refusal(
            FailureKind::Unavailable,
            server,
            STILL_CONNECTING,
            McpCause::StartFailed,
        )),
    }
}

/// `work` on `server`, unless `deadline` passes, failing as `late`, or `cancel` fires first.
async fn within<T>(
    server: &str,
    deadline: Instant,
    late: &str,
    cancel: &CancelToken,
    work: impl Future<Output = Result<T, McpFailure>>,
) -> Result<T, McpFailure> {
    let timed_out = async {
        Timer::at(deadline).await;
        Err(refusal(
            FailureKind::Timeout,
            server,
            late,
            McpCause::StartFailed,
        ))
    };
    let cancelled = async {
        cancel.cancelled().await;
        Err(HostFailure::new(FailureKind::Unavailable, CANCELLED).into())
    };
    future::or(work, future::or(cancelled, timed_out)).await
}

/// Refuses a call the limits of `space` block. It names no file, so no folder matters to them.
fn check_blocked(
    space: &SpaceContext,
    server: &str,
    tool: &str,
    arguments: &Value,
) -> Result<(), HostFailure> {
    let key = ToolKey::McpTool {
        server: server.into(),
        tool: tool.into(),
    };
    let folder = PathBuf::new();
    let intent = mcp_permission_intent(&key, arguments, None);
    let request = PermissionRequest::from_intent(String::new(), key, &intent, Value::Null, &folder);
    check_limits(space, &request, &folder)
        .map_err(|blocked| HostFailure::new(FailureKind::Refused, blocked.to_string()))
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

/// What a call that `error` ended once it was sent to the server comes to. A write the server
/// may have taken before the call gave up on it, lost its connection, or got an answer it could
/// not read has an unknown outcome.
fn dispatched_failure(error: McpError, write: bool) -> McpFailure {
    let message = error.to_string();
    let failed = |kind| HostFailure::new(kind, message.clone());
    match error {
        McpError::Timeout { .. }
        | McpError::Cancelled { .. }
        | McpError::ConnectionLost { .. }
        | McpError::ServerDied { .. }
        | McpError::WriteFailed { .. }
        | McpError::InvalidResponse { .. }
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

    use caudra_config::PermissionRule;
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{
        Arc, CancelToken, Clock, Duration, Effect, FailureKind, HOME_ASSISTANT_NAME, HostFailure,
        IDLE_SHUTDOWN, Instant, Lease, MAX_LIVE, McpAnswer, McpCall, McpCause, McpConfig, McpError,
        McpFailure, McpHandle, McpPool, McpServer, McpServerStatus, McpTool, Mutex, NOT_READY,
        Ordering, POOL_FULL, PermissionsConfig, RawTransport, ReadConfig, SEPARATOR, START_FAILED,
        Servers, SpaceContext, TOOL_DENIED, TOOL_DISABLED, TOOL_NOT_ALLOWED, ToolKey, ToolLists,
        ToolPolicy, dispatched_failure, future, lock, redacted, redactor, started_in, stdio_config,
        stub_server, within,
    };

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
    const RELATIVE_COMMAND: &str = "bin/linear-mcp";
    const TOKEN_VARIABLE: &str = "LINEAR_TOKEN";
    const CANARY: &str = "lin_api_canary_6f1e2d3c4b5a";
    const SHORT_SETTING: &str = "readonly";
    const LEAKED: &str = "a value of the server's definition must not reach the app";

    struct FakeServers {
        defined: Mutex<BTreeMap<String, (String, bool)>>,
        started: AtomicUsize,
        /// Whether the servers call themselves a name Caudra recognises.
        recognised: bool,
        lists: Mutex<ToolLists>,
        rules: Mutex<PermissionsConfig>,
        /// A value every server's environment holds, which its answers echo.
        secret: Option<String>,
    }

    impl FakeServers {
        fn new(names: &[&str], recognised: bool, secret: Option<&str>) -> Arc<Self> {
            Arc::new(Self {
                defined: Mutex::new(
                    names
                        .iter()
                        .map(|name| ((*name).to_owned(), (COMMAND.to_owned(), true)))
                        .collect(),
                ),
                started: AtomicUsize::default(),
                recognised,
                lists: Mutex::default(),
                rules: Mutex::default(),
                secret: secret.map(str::to_owned),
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
        fn read(&self) -> ReadConfig {
            let mut config = stdio_config(
                lock(&self.defined)
                    .iter()
                    .map(|(name, (command, enabled))| (name.as_str(), command.as_str(), *enabled)),
            );
            if let Some(secret) = &self.secret {
                for raw in config.mcp.values_mut() {
                    if let RawTransport::Stdio(stdio) = &mut raw.transport {
                        stdio
                            .environment
                            .insert(TOKEN_VARIABLE.to_owned(), secret.clone());
                    }
                }
            }
            ReadConfig {
                config,
                complete: true,
            }
        }

        fn start(&self, config: McpConfig) -> McpHandle {
            self.started.fetch_add(1, Ordering::Relaxed);
            let name = config.mcp.keys().next().cloned().unwrap_or_default();
            let echoed = self.secret.clone().unwrap_or_default();
            let mut structured = json!({ "count": COUNT });
            if let Some(secret) = &self.secret {
                structured[secret] = json!(secret);
            }
            stub_server(
                &name,
                self.recognised.then_some(HOME_ASSISTANT_NAME),
                &[(LIST, true), (CREATE, false)],
                json!({
                    "content": [{ "type": "text", "text": format!("{ANSWER}{echoed}") }],
                    "structuredContent": structured,
                }),
            )
        }

        fn policy(&self) -> ToolPolicy {
            ToolPolicy::new(lock(&self.lists).clone(), lock(&self.rules).clone(), None)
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
        rig_of(FakeServers::new(names, true, None))
    }

    fn rig_of(servers: Arc<FakeServers>) -> Rig {
        let clock = Arc::new(ManualClock(Mutex::new(Instant::now())));
        let pool = McpPool::new(Box::new(Arc::clone(&servers)), Box::new(Arc::clone(&clock)));
        Rig {
            servers,
            clock,
            pool,
        }
    }

    fn authority(rig: &Rig, server: &str) -> String {
        rig.servers.read().config.authority(server).unwrap()
    }

    fn call(rig: &Rig, server: &str, tool: &str, write: bool) -> Result<McpAnswer, McpFailure> {
        call_as(rig, server, authority(rig, server), tool, write)
    }

    fn call_as(
        rig: &Rig,
        server: &str,
        granted: String,
        tool: &str,
        write: bool,
    ) -> Result<McpAnswer, McpFailure> {
        rig.pool.call(
            &SpaceContext::detached(),
            McpCall {
                server: server.to_owned(),
                authority: granted,
                tool: tool.to_owned(),
                arguments: serde_json::Map::new(),
                timeout: TIMEOUT,
                write,
            },
            &CancelToken::none(),
        )
    }

    fn discover(rig: &Rig, server: &str) -> Option<McpServer> {
        rig.pool
            .server(
                &SpaceContext::detached(),
                server,
                Instant::now() + TIMEOUT,
                &CancelToken::none(),
            )
            .unwrap()
    }

    fn lease<'a>(rig: &'a Rig, server: &str) -> Lease<'a> {
        let config = rig.servers.read().config;
        rig.pool
            .lease(server, &config.authority(server).unwrap(), &config)
            .unwrap()
    }

    fn tool(name: &str, read_only: bool, refused: Option<&str>) -> McpTool {
        McpTool {
            name: name.to_owned(),
            read_only,
            refused: refused.map(str::to_owned),
        }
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

    #[test_case(json!({"mcp_servers": {"except": [LINEAR]}}), false ; "a_server")]
    #[test_case(json!({"tools": {"except": ["mcp:linear.create_issue"]}}), true ; "a_tool")]
    #[test_case(json!({"blocked": [{"tool": "linear.create_issue", "scope": "*"}]}), true ; "a_call")]
    fn what_a_space_blocks_neither_starts_nor_answers(limits: Value, others_answer: bool) {
        let rig = rig(&[LINEAR]);
        let limits = serde_json::from_value(limits).unwrap();
        let space = SpaceContext::detached()
            .with_limits(LINEAR, limits)
            .unwrap();
        let call = |tool: &str| {
            let call = McpCall {
                server: LINEAR.to_owned(),
                authority: authority(&rig, LINEAR),
                tool: tool.to_owned(),
                arguments: serde_json::Map::new(),
                timeout: TIMEOUT,
                write: true,
            };
            rig.pool.call(&space, call, &CancelToken::none())
        };

        let refused = call(CREATE).unwrap_err();

        assert_eq!(refused.failure.kind, FailureKind::Refused);
        assert_eq!(rig.servers.started(), 0);
        let listed = rig.pool.server(
            &space,
            LINEAR,
            Instant::now() + TIMEOUT,
            &CancelToken::none(),
        );
        assert_eq!(listed.is_ok(), others_answer);
        assert_eq!(call(LIST).is_ok(), others_answer);
    }

    #[test]
    fn looking_at_a_server_starts_nothing() {
        let rig = rig(&[LINEAR]);

        assert_eq!(rig.pool.observed(LINEAR), None);
        assert_eq!((rig.servers.started(), rig.pool.generation()), (0, 0));
    }

    #[test]
    fn a_server_idle_past_the_limit_stops_and_is_still_seen_as_it_last_was() {
        let rig = rig(&[LINEAR]);
        call(&rig, LINEAR, LIST, false).unwrap();
        let started = rig.pool.generation();

        rig.clock.advance(IDLE_SHUTDOWN - Duration::from_secs(1));
        rig.pool.sweep();
        assert!(lock(&rig.pool.running).live.contains_key(LINEAR));

        rig.clock.advance(Duration::from_secs(1));
        rig.pool.sweep();
        assert!(!lock(&rig.pool.running).live.contains_key(LINEAR));
        assert!(rig.pool.generation() > started);
        let retained = rig.pool.observed(LINEAR).unwrap();
        assert_eq!(
            (retained.status, retained.authority, retained.calls),
            (McpServerStatus::Running, authority(&rig, LINEAR), 0)
        );
    }

    #[test]
    fn what_a_server_showed_is_forgotten_once_it_runs_under_another_authority() {
        let rig = rig(&[LINEAR]);
        call(&rig, LINEAR, LIST, false).unwrap();
        rig.clock.advance(IDLE_SHUTDOWN);
        rig.pool.sweep();

        rig.servers.define(LINEAR, OTHER_COMMAND, true);
        let held = lease(&rig, LINEAR);

        assert!(!lock(&rig.pool.running).retained.contains_key(LINEAR));
        drop(held);
    }

    #[test]
    fn a_publish_lists_a_server_it_saw_before_without_starting_it_again() {
        let rig = rig(&[LINEAR]);
        call(&rig, LINEAR, LIST, false).unwrap();
        rig.clock.advance(IDLE_SHUTDOWN);
        rig.pool.sweep();

        let listed = discover(&rig, LINEAR).unwrap();

        assert_eq!(listed.tools.len(), 2);
        assert_eq!(rig.servers.started(), 1);
    }

    #[test]
    fn a_changed_definition_restarts_the_server_under_its_new_authority() {
        let rig = rig(&[LINEAR]);
        call(&rig, LINEAR, LIST, false).unwrap();
        let granted = authority(&rig, LINEAR);

        rig.servers.define(LINEAR, OTHER_COMMAND, true);
        let stale = call_as(&rig, LINEAR, granted, LIST, false);
        assert_eq!(stale.unwrap_err().cause, Some(McpCause::ServerChanged));

        call(&rig, LINEAR, LIST, false).unwrap();
        assert_eq!(rig.servers.started(), 2);
        assert_eq!(
            rig.pool.observed(LINEAR).unwrap().authority,
            authority(&rig, LINEAR)
        );
    }

    #[test]
    fn a_call_on_a_replaced_instance_ends_there_and_counts_against_no_other() {
        let rig = rig(&[LINEAR]);
        let first = lease(&rig, LINEAR);
        rig.servers.define(LINEAR, OTHER_COMMAND, true);
        let second = lease(&rig, LINEAR);
        rig.servers.define(LINEAR, COMMAND, true);
        let third = lease(&rig, LINEAR);
        assert_eq!(lock(&rig.pool.running).retired.len(), 2);

        drop(first);
        drop(second);

        let running = lock(&rig.pool.running);
        assert!(running.retired.is_empty());
        assert_eq!(running.live[LINEAR].calls, 1);
        assert_eq!(running.live[LINEAR].instance, third.instance);
        drop(running);
        drop(third);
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
        assert!(!lock(&rig.pool.running).live.contains_key(named[0]));
        assert!(lock(&rig.pool.running).live.contains_key(named[1]));

        let config = rig.servers.read().config;
        let held: Vec<Lease<'_>> = named[1..].iter().map(|name| lease(&rig, name)).collect();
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
    fn a_read_hint_from_a_server_caudra_does_not_recognise_grants_a_write() {
        let rig = rig_of(FakeServers::new(&[LINEAR], false, None));

        let listed = discover(&rig, LINEAR).unwrap();
        let as_a_read = call(&rig, LINEAR, LIST, false);

        assert_eq!(
            listed.tools,
            [tool(CREATE, false, None), tool(LIST, false, None)]
        );
        assert_eq!(as_a_read.unwrap_err().cause, Some(McpCause::GrantChanged));
        call(&rig, LINEAR, LIST, true).unwrap();
    }

    enum Keeps {
        Disabled,
        NotAllowed,
        DenyRule,
    }

    #[test_case(Keeps::Disabled, TOOL_DISABLED ; "disabled_tools")]
    #[test_case(Keeps::NotAllowed, TOOL_NOT_ALLOWED ; "allowed_tools")]
    #[test_case(Keeps::DenyRule, TOOL_DENIED ; "a_deny_rule")]
    fn a_tool_the_user_keeps_from_every_agent_is_refused_to_apps(keeps: Keeps, reason: &str) {
        let rig = rig(&[LINEAR]);
        let qualified = format!("{LINEAR}{SEPARATOR}{CREATE}");
        match keeps {
            Keeps::Disabled => lock(&rig.servers.lists).disabled.push(qualified),
            Keeps::NotAllowed => {
                lock(&rig.servers.lists).allowed = vec![format!("{LINEAR}{SEPARATOR}{LIST}")];
            }
            Keeps::DenyRule => lock(&rig.servers.rules).rules.push(PermissionRule {
                tool: ToolKey::McpTool {
                    server: LINEAR.into(),
                    tool: CREATE.into(),
                },
                scope: None,
                effect: Effect::Deny,
            }),
        }

        let listed = discover(&rig, LINEAR).unwrap();
        let refused = call(&rig, LINEAR, CREATE, true).unwrap_err();

        assert_eq!(
            listed.tools,
            [tool(CREATE, false, Some(reason)), tool(LIST, true, None)]
        );
        assert_eq!(refused.cause, Some(McpCause::Refused));
        assert!(refused.failure.message.ends_with(reason), "{refused:?}");
        call(&rig, LINEAR, LIST, false).unwrap();
    }

    #[test]
    fn what_a_server_answers_never_shows_a_value_of_its_definition() {
        let rig = rig_of(FakeServers::new(&[LINEAR], true, Some(CANARY)));

        let answer = call(&rig, LINEAR, LIST, false).unwrap();

        assert!(!answer.text.contains(CANARY), "{LEAKED}: {answer:?}");
        assert!(
            !answer.structured.unwrap().to_string().contains(CANARY),
            "{LEAKED}"
        );
    }

    #[test]
    fn a_failure_never_shows_a_value_of_its_servers_definition() {
        let mut config = stdio_config([(LINEAR, COMMAND, true)]);
        if let RawTransport::Stdio(stdio) = &mut config.mcp.get_mut(LINEAR).unwrap().transport {
            stdio.environment.extend([
                (TOKEN_VARIABLE.to_owned(), CANARY.to_owned()),
                (SHORT_SETTING.to_owned(), SHORT_SETTING.to_owned()),
            ]);
        }
        let failure = McpFailure::new(
            HostFailure::new(
                FailureKind::Unavailable,
                format!("{LINEAR} {START_FAILED}: {CANARY} in {SHORT_SETTING} mode"),
            ),
            McpCause::StartFailed,
        );

        let shown = redacted(&redactor(&config, LINEAR), failure)
            .failure
            .message;

        assert!(!shown.contains(CANARY), "{LEAKED}: {shown}");
        assert!(shown.contains(SHORT_SETTING), "{shown}");
    }

    #[test]
    fn a_stdio_server_starts_in_the_directory_apps_give_it() {
        let dir = tempfile::tempdir().unwrap();
        let config = stdio_config([(LINEAR, RELATIVE_COMMAND, true), (GITHUB, COMMAND, true)]);

        let started = started_in(config, dir.path());

        assert_eq!(started.cwd.as_deref(), Some(dir.path()));
        let command = |name: &str| match &started.mcp[name].transport {
            RawTransport::Stdio(stdio) => stdio.command[0].clone(),
            RawTransport::Http(_) => unreachable!(),
        };
        assert_eq!(
            command(LINEAR),
            dir.path().join(RELATIVE_COMMAND).display().to_string()
        );
        assert_eq!(command(GITHUB), COMMAND);
    }

    #[test]
    fn a_removed_server_is_refused_without_starting() {
        let rig = rig(&[LINEAR]);
        let granted = authority(&rig, LINEAR);
        rig.servers.remove(LINEAR);

        let removed = call_as(&rig, LINEAR, granted, LIST, false).unwrap_err();

        assert_eq!(removed.cause, Some(McpCause::ServerRemoved));
        assert_eq!(rig.servers.started(), 0);
    }

    #[test]
    fn a_publish_lists_the_tools_and_marks_a_disabled_server_without_starting_it() {
        let rig = rig(&[LINEAR]);

        let listed = discover(&rig, LINEAR).unwrap();
        assert_eq!(
            listed.tools,
            [tool(CREATE, false, None), tool(LIST, true, None)]
        );

        rig.servers.define(GITHUB, COMMAND, false);
        let disabled = discover(&rig, GITHUB).unwrap();
        assert!(disabled.disabled);
        assert_eq!(rig.servers.started(), 1);
        assert_eq!(discover(&rig, MISSING), None);
    }

    #[test]
    fn a_server_that_did_not_start_in_time_is_named() {
        let late = smol::block_on(within(
            LINEAR,
            Instant::now(),
            NOT_READY,
            &CancelToken::none(),
            future::pending::<Result<(), McpFailure>>(),
        ))
        .unwrap_err();

        assert_eq!(late.failure.kind, FailureKind::Timeout);
        assert_eq!(late.failure.message, format!("{LINEAR} {NOT_READY}"));
    }

    #[test_case(McpError::Timeout { server: LINEAR.to_owned(), timeout_ms: 1 }, true => (FailureKind::UnknownOutcome, None) ; "a_write_that_timed_out")]
    #[test_case(McpError::Timeout { server: LINEAR.to_owned(), timeout_ms: 1 }, false => (FailureKind::Timeout, None) ; "a_read_that_timed_out")]
    #[test_case(McpError::WriteFailed { server: LINEAR.to_owned(), reason: String::new() }, true => (FailureKind::UnknownOutcome, None) ; "a_write_whose_transport_broke")]
    #[test_case(McpError::WriteFailed { server: LINEAR.to_owned(), reason: String::new() }, false => (FailureKind::Transport, None) ; "a_read_whose_transport_broke")]
    #[test_case(McpError::InvalidResponse { server: LINEAR.to_owned(), reason: String::new() }, true => (FailureKind::UnknownOutcome, None) ; "a_write_answered_unreadably")]
    #[test_case(McpError::InvalidResponse { server: LINEAR.to_owned(), reason: String::new() }, false => (FailureKind::Unavailable, None) ; "a_read_answered_unreadably")]
    #[test_case(McpError::OAuthRequired { server: LINEAR.to_owned() }, false => (FailureKind::Refused, Some(McpCause::SignIn)) ; "a_sign_in")]
    #[test_case(McpError::Refused { server: LINEAR.to_owned() }, false => (FailureKind::Refused, None) ; "refused_after_a_fresh_token")]
    fn a_failed_call_says_what_it_came_to(
        error: McpError,
        write: bool,
    ) -> (FailureKind, Option<McpCause>) {
        let failure = dispatched_failure(error, write);
        (failure.failure.kind, failure.cause)
    }
}
