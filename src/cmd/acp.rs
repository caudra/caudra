use std::env;
use std::future::ready;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use caudra_acp::native::{FORK_ADOPTION_INTENT, HostPlanHandoff, IMPLEMENT_INTENT, Resolving};
use caudra_acp::{
    AcpAccounts, AcpParams, AcpRuntime, AcpRuntimeGuard, AcpRuntimeResolver, ForkRunner, HostLua,
};
use color_eyre::Result;
use color_eyre::eyre::Context;

use caudra_agent::command;
use caudra_agent::headless;
use caudra_agent::peers::PeerHost;
use caudra_agent::prompt::profile::PromptProfileCatalog;
use caudra_agent::session::changes::ChangeStores;
use caudra_agent::session::control::{ForkedSession, HostImplemented};
use caudra_agent::tools::ToolRegistry;
use caudra_config::{
    BrowserConfig, CodeIntelConfig, ConnectConfig, Feature, FeatureFlags, LinkConfig,
    MessagingConfig, ProviderConfig, PushConfig, ServeConfig, WorktreesConfig, load_permissions,
};
use caudra_lua::{EventHandle, PluginHost};
use caudra_providers::Timeouts;
use caudra_providers::model::Model;
use caudra_providers::provider::available_model_specs;
use caudra_serve::MailLink;
use caudra_storage::id::SessionId;
use caudra_storage::sessions::StoredMode;
use caudra_storage::workspace_binding::StoredWorkspaceBinding;
use caudra_storage::{EphemeralRoot, StateDir, hold_instance};
use caudra_workcell::automation_http_client;

use super::workcell_runtime::WorkcellRuntime;
use crate::cli::{Cli, WorkcellSelectorArgs};
use crate::setup::{self, LoggingGuard};
use crate::startup::Startup;

/// Why a host with no front end refuses a fork a controller across a link asked for, after
/// the intent's name, unless it runs the fork itself.
pub(super) const NO_FORK_FRONT_END: &str = "needs a front end on the host to open the fork in";
/// Why a host with no front end refuses a plan's implementation a controller across a link
/// asked for, after the intent's name, unless it runs fresh sessions itself.
pub(super) const NO_IMPLEMENT_FRONT_END: &str =
    "needs a front end on the host to open the fresh session in";

/// What runs the forks a host's sessions adopt, once a host that runs them itself says so:
/// `caudra serve`, whose clients open the fork it runs. `caudra acp` leaves it empty.
pub(super) type HostForks = Arc<OnceLock<ForkRunner>>;

/// What a session reaches of the host that runs it, beyond its own runtime.
struct HostReach {
    peer_host: Option<Arc<PeerHost>>,
    forks: HostForks,
}

/// What the command line turned off for every session.
struct Skipped {
    jit: bool,
    snapshots: bool,
    commands: bool,
}

struct SessionResources {
    plugin_host: Option<PluginHost>,
    _runtime: Arc<WorkcellRuntime>,
}

impl AcpRuntimeGuard for SessionResources {
    fn shutdown(&mut self) -> std::result::Result<(), String> {
        if let Some(mut host) = self.plugin_host.take() {
            host.shutdown_checked().map_err(|error| error.to_string())?;
        }
        Ok(())
    }
}

impl Drop for SessionResources {
    fn drop(&mut self) {
        if let Err(error) = self.shutdown() {
            tracing::error!(%error, "ACP plugin shutdown failed");
        }
    }
}

/// The Lua of one session `caudra acp` or `caudra serve` runs, which clicks the buffers its
/// tools show, and clicks none with Lua plugins off. Such a host has no front end to open a fork
/// or a fresh session in, so it runs one itself when its `forks` can, Lua or not, and refuses it
/// otherwise.
pub(super) struct SessionLua {
    pub(super) lua: EventHandle,
    pub(super) forks: HostForks,
}

impl HostLua for SessionLua {
    fn click(&self, buffer_id: u64, row: usize) -> Resolving<bool> {
        let lua = self.lua.clone();
        Box::pin(async move { Ok(lua.click_buffer(buffer_id, row).await) })
    }

    fn adopt_fork(&self, fork: ForkedSession) -> Resolving<SessionId> {
        match self.forks.get() {
            Some(forks) => forks.run(fork),
            None => Box::pin(ready(Err(format!(
                "{FORK_ADOPTION_INTENT} {NO_FORK_FRONT_END}"
            )))),
        }
    }

    fn implement(&self, handoff: HostPlanHandoff) -> Resolving<HostImplemented> {
        match self.forks.get() {
            Some(forks) => forks.implement(handoff),
            None => Box::pin(ready(Err(format!(
                "{IMPLEMENT_INTENT} {NO_IMPLEMENT_FRONT_END}"
            )))),
        }
    }
}

/// The accounts as `caudra acp` was started on: the same model resolution
/// and provider config, read again whenever the server asks.
struct CliAccounts {
    model_arg: Option<String>,
    provider: ProviderConfig,
    storage: StateDir,
}

pub(super) fn accounts(
    model_arg: Option<&str>,
    provider: &ProviderConfig,
    storage: &StateDir,
) -> Arc<dyn AcpAccounts> {
    Arc::new(CliAccounts {
        model_arg: model_arg.map(str::to_owned),
        provider: provider.clone(),
        storage: storage.clone(),
    })
}

impl AcpAccounts for CliAccounts {
    fn check(&self, model: &Model) -> std::result::Result<(), String> {
        caudra_acp::check_credentials(model)
    }

    fn default_model(&self) -> std::result::Result<Model, String> {
        resolve_acp_model(self.model_arg.as_deref(), &self.provider, &self.storage)
            .map_err(|error| error.to_string())
    }

    fn model_specs(&self) -> Vec<String> {
        available_model_specs(&self.provider.model_policy)
    }
}

/// A machine signed in nowhere still starts when nothing names a model, so
/// the editor connects and its sessions ask for the sign-in.
fn resolve_acp_model(
    model_arg: Option<&str>,
    provider: &ProviderConfig,
    storage: &StateDir,
) -> Result<Model> {
    setup::resolve_model(model_arg, provider, storage, StoredMode::Build).or_else(|error| {
        if model_arg.is_some() || provider.default_model.is_some() {
            return Err(error);
        }
        setup::signed_out_model(&provider.model_policy).ok_or(error)
    })
}

/// The tools every session registers, by name and kind and with no host to
/// run them, so a stored session read shows its calls as a running one does.
fn stored_tools(features: FeatureFlags) -> Result<Arc<ToolRegistry>> {
    let tools = Arc::new(ToolRegistry::default());
    caudra_workcell::register_presentation(&tools)
        .and_then(|()| caudra_agent::tools::native::register(&tools, features))
        .context("register the tools a stored session shows")?;
    Ok(tools)
}

#[allow(
    clippy::needless_update,
    reason = "in debug builds, AcpRuntime has a scripted-model field this leaves unset"
)]
fn runtime_resolver(
    storage: StateDir,
    selection: WorkcellSelectorArgs,
    startup: Startup,
    runs_lua: bool,
    skipped: Skipped,
    HostReach { peer_host, forks }: HostReach,
) -> AcpRuntimeResolver {
    let change_stores = ChangeStores::default();
    Arc::new(
        move |cwd: PathBuf, stored: Option<StoredWorkspaceBinding>| {
            let resolve = || -> Result<AcpRuntime> {
                let mut selection = selection.clone();
                startup.features.require_source(stored.as_ref())?;
                if let Some(binding) = &stored {
                    super::sandbox::recover_binding_source(&mut selection, &storage, binding)?;
                }
                let registry = Arc::new(ToolRegistry::default());
                let runtime = Arc::new(WorkcellRuntime::initialize_session(
                    &selection,
                    &cwd,
                    &storage,
                    &registry,
                    startup.features,
                )?);
                if !runtime.is_remote() {
                    super::adopt_checkout_state(&storage, &cwd);
                    super::reconcile_worktrees(&storage, &cwd);
                }
                if stored.is_some() {
                    StoredWorkspaceBinding::validate_resume_identity(
                        stored.as_ref(),
                        runtime.stored_binding(),
                    )?;
                }
                let plugin_host = super::plugin_host(
                    runs_lua,
                    skipped.jit,
                    Arc::clone(&registry),
                    Some(cwd.clone()),
                    false,
                )?;
                let mut config =
                    super::load_settings(&plugin_host, &startup, &cwd, runtime.is_remote())?
                        .into_config_with_plugin_tools(false, &plugin_host.tool_names())?;
                config.storage.snapshots.enabled &= !skipped.snapshots;
                config.permissions = if runtime.is_remote() {
                    caudra_config::load_global_permissions()
                } else {
                    load_permissions(&cwd)
                };
                super::apply_startup_policy(&mut config, startup.features);
                config.permissions.yolo |= config.always_yolo;
                config.validate()?;
                if let Some(host) = runtime.local_host() {
                    host.websearch().apply(&config.websearch);
                }
                super::configure_native_tools(&config);
                super::install_native_permission_rules(&plugin_host.plugin_rules(), &cwd, &config.agent.memory);
                plugin_host.warm_jit();
                let seed_permission_mode = Some(super::permission_mode_seed(&config));
                let packs = config.agent.builtin_skills.packs();
                let custom_commands = match runtime.remote_project_context() {
                    _ if skipped.commands => Vec::new(),
                    Some(context) => command::discover_remote_commands(context, &packs),
                    None => command::discover_commands(&cwd, &packs),
                };
                Ok(AcpRuntime {
                    custom_commands: Arc::from(custom_commands),
                    prompt_slots: Some(Arc::new(plugin_host.event_handle())),
                    session_hooks: Some(Arc::new(plugin_host.event_handle())),
                    host_lua: Some(Arc::new(SessionLua {
                        lua: plugin_host.event_handle(),
                        forks: Arc::clone(&forks),
                    }) as Arc<dyn HostLua>),
                    prompt_profiles: Arc::new(PromptProfileCatalog::discover_user(
                        config.agent.builtin_skills.pstack,
                    )),
                    config: config.agent,
                    permissions_config: config.permissions,
                    decisions_config: config.decisions,
                    seed_permission_mode,
                    snapshots: config.storage.snapshots,
                    change_stores: runtime.change_stores(&storage, &change_stores),
                    plugin_rules: plugin_host.plugin_rules(),
                    registry,
                    workspace_binding: runtime.stored_binding().cloned(),
                    workspace_session: runtime.workspace_session().cloned(),
                    remote_project_context: runtime.remote_project_context().cloned(),
                    local_documents: runtime.local_documents().cloned(),
                    automations: config.automations,
                    autopilot: config.autopilot,
                    automation_http: automation_http_client(),
                    peer_host: peer_host.clone().filter(|_| !runtime.is_remote()),
                    remote_environment: runtime.is_remote().then(|| {
                        caudra_agent::headless::RemoteEnvironment {
                            cwd: runtime.display().cwd.clone(),
                            platform: runtime.display().platform.clone(),
                        }
                    }),
                    guard: Some(Box::new(SessionResources {
                        plugin_host: Some(plugin_host),
                        _runtime: runtime,
                    })),
                    ..AcpRuntime::default()
                })
            };
            resolve().map_err(|error| {
                format!("ACP runtime resolution failed; detached, no local fallback: {error}")
            })
        },
    )
}

pub fn run(model_arg: Option<&str>, cli: &Cli) -> Result<()> {
    let started = Instant::now();
    let storage = StateDir::resolve().context("resolve data directory")?;
    let _instance = hold_instance(&storage).context("register this Caudra as running")?;
    let served = prepare(model_arg, cli, storage, setup::MODE_ACP, started)?;
    let _mail_link = served
        .peer_host
        .as_deref()
        .and_then(|host| MailLink::start(&served.storage, &served.link, host));
    caudra_acp::run(served.params)
}

/// What serves ACP, `caudra acp` on stdio and `caudra serve` to its sockets,
/// and what must live as long as it does.
pub(super) struct Served {
    pub params: AcpParams,
    pub storage: StateDir,
    pub worktrees: WorktreesConfig,
    pub guards: ServedGuards,
    /// Whom `caudra serve` answers besides its own addresses.
    pub serve: ServeConfig,
    pub browser: BrowserConfig,
    pub code_intel: CodeIntelConfig,
    /// What a hub may do here, for `caudra node`.
    pub link: LinkConfig,
    /// The relay `caudra serve` connects through, while the experiment is on.
    pub connect: Option<ConnectConfig>,
    /// Where `caudra serve` pushes to the mobile apps, while the experiment is on.
    pub push: Option<PushConfig>,
    pub forks: HostForks,
    /// What the sessions message through, while that experiment is on and it
    /// started.
    pub peer_host: Option<Arc<PeerHost>>,
    pub messaging: MessagingConfig,
    /// Keeps the global memory collections in step through the hub: off
    /// while `[memory] global_dir` holds them.
    pub memory_sync: bool,
}

/// The ephemeral state root and the log sink, held for their `Drop`.
pub(super) struct ServedGuards {
    pub ephemeral_root: Option<EphemeralRoot>,
    pub logging: LoggingGuard,
}

/// Loads config, plugins, the model, and logging, then builds the ACP params
/// and their per-session runtime resolver: the one way every ACP server is
/// set up. `started` is when the process began resolving `storage`.
pub(super) fn prepare(
    model_arg: Option<&str>,
    cli: &Cli,
    storage: StateDir,
    mode: &'static str,
    started: Instant,
) -> Result<Served> {
    caudra_providers::tokens::warm_up();
    // Every phase up to `init_logging` runs without a subscriber, so its cost is
    // invisible unless it is measured here and reported once the sink exists.
    let mut phase_start = started;
    let mut lap = || {
        let elapsed = phase_start.elapsed().as_millis() as u64;
        phase_start = Instant::now();
        elapsed
    };
    let state_dir_ms = lap();
    caudra_providers::model_registry::load_from_storage(&storage)
        .context("load model purpose bindings")?;
    caudra_providers::calibration::load_from_storage(&storage);
    let model_registry_ms = lap();

    let cwd = env::current_dir().unwrap_or_else(|_| ".".into());
    caudra_config::load_global_env_file();

    let mut plugin_host = super::cli_plugin_host(cli, Arc::new(ToolRegistry::default()))?;
    let mut config = super::load_settings(&plugin_host, &cli.startup, &cwd, true)?
        .into_config_with_plugin_tools(false, &plugin_host.tool_names())
        .context("invalid config")?;
    config.permissions = caudra_config::load_global_permissions();
    super::apply_startup_policy(&mut config, cli.startup.features);

    if cli.yolo || config.always_yolo {
        config.permissions.yolo = true;
    }
    config.validate()?;
    let (storage, ephemeral_root) =
        super::run_storage(storage, cli.ephemeral || config.storage.ephemeral)?;
    super::configure_native_tools(&config);
    caudra_providers::model_data::start_refresh(&config.models);
    caudra_providers::accounts::start_account_refresh();
    super::install_native_permission_rules(&plugin_host.plugin_rules(), &cwd, &config.agent.memory);

    plugin_host.warm_jit();

    let timeouts = Timeouts {
        connect: config.provider.connect_timeout,
        stream: config.provider.stream_timeout,
    };

    let model = resolve_acp_model(model_arg, &config.provider, &storage)?;
    let build_stack_ms = lap();

    let logging = setup::init_logging(&config.storage);
    let init_logging_ms = lap();
    cli.startup.upgrade.log();
    setup::apply_storage_limits(&config.storage);
    setup::register_change_stores();
    setup::init_telemetry(&config.telemetry);
    setup::install_panic_log_hook();
    setup::warn_ignored_provider_fields();
    setup::report_startup(mode, Some(&model), &cwd);
    tracing::info!(
        state_dir_ms,
        model_registry_ms,
        build_stack_ms,
        init_logging_ms,
        total_ms = started.elapsed().as_millis() as u64,
        "startup phases"
    );

    let thinking = config
        .always_thinking
        .clone()
        .map(caudra_providers::ThinkingConfig::from);

    plugin_host.shutdown_checked()?;
    let stored_tools = stored_tools(cli.startup.features)?;
    let accounts = accounts(model_arg, &config.provider, &storage);
    let forks = HostForks::default();
    let peer_host = headless::messaging_host(config.agent.features);
    Ok(Served {
        params: AcpParams {
            model,
            timeouts,
            thinking,
            system_prompt_profile_override: cli.system_prompt_profile.clone(),
            permission_mode: cli.permission_mode_override(),
            model_policy: Arc::new(config.provider.model_policy.clone()),
            accounts,
            stored_tools,
            runtime_resolver: runtime_resolver(
                storage.clone(),
                cli.workcell.clone(),
                cli.startup.clone(),
                cli.runs_lua(),
                Skipped {
                    jit: cli.no_jit,
                    snapshots: cli.no_snapshots,
                    commands: cli.no_commands,
                },
                HostReach {
                    peer_host: peer_host.clone(),
                    forks: Arc::clone(&forks),
                },
            ),
        },
        storage,
        worktrees: config.worktrees,
        guards: ServedGuards {
            ephemeral_root,
            logging,
        },
        serve: config.serve,
        browser: config.agent.browser.clone(),
        code_intel: config.agent.code_intel.clone(),
        link: config.link,
        connect: cli
            .startup
            .features
            .enabled(Feature::Connect)
            .then_some(config.connect),
        push: cli
            .startup
            .features
            .enabled(Feature::Push)
            .then_some(config.push),
        forks,
        peer_host,
        messaging: config.agent.messaging,
        memory_sync: config.agent.memory.global_dir.is_none(),
    })
}

#[cfg(test)]
mod tests {
    use caudra_agent::tools::VIEW_IMAGE_TOOL_NAME;
    use test_case::test_case;

    use super::*;

    const READ_KIND: &str = "read";
    const EDIT_KIND: &str = "edit";

    #[test_case("file_read", READ_KIND ; "workcell_read")]
    #[test_case("file_edit", EDIT_KIND ; "workcell_edit")]
    #[test_case(VIEW_IMAGE_TOOL_NAME, READ_KIND ; "native")]
    fn stored_tools_carry_the_kinds_a_session_registers(name: &str, kind: &str) {
        let tools = stored_tools(FeatureFlags::all()).unwrap();
        let entry = tools.get(name).expect("registered");
        assert_eq!(entry.tool.tool_kind(), Some(kind));
    }
}
