mod acp;
mod agents;
mod batch;
mod browser_open;
mod browser_profiles;
mod commissions;
mod computer;
mod config;
mod connect;
mod decisions;
mod embeddings;
mod endpoints;
#[cfg(unix)]
mod held_terminals;
mod hub_firewall;
mod images;
#[cfg(unix)]
mod keys;
mod limits;
mod link;
mod logs;
mod memory;
mod message;
mod mobile;
mod node;
mod open;
mod permissions;
mod project;
#[cfg(unix)]
mod prompt;
mod provider_accounts;
mod restart;
mod serve;
#[cfg(unix)]
mod serve_keys;
mod service;
mod session_controls;
#[cfg(unix)]
mod session_holder;
mod space;
mod speed;
mod storage;
mod structured;
mod subcmd;
mod tui;
mod usage;
mod workcell_runtime;
#[cfg(target_os = "linux")]
pub use workcell_runtime::computer_tools;
mod worktree;

use std::any::Any;
use std::env;
use std::ffi::OsString;
use std::io;
use std::iter;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use color_eyre::Result;
use color_eyre::eyre::{Context, bail, ensure};

use caudra_agent::origin_capture::SESSION_VARIABLE;
use caudra_agent::peers::hub::OWNER_ONLY;
use caudra_agent::scratch;
use caudra_agent::speed::SpeedModels;
use caudra_agent::tools::ToolRegistry;
use caudra_agent::tools::native::browser;
use caudra_agent::tools::native::skill::{
    BuiltinSkill, host_skill, install_builtin_skill, remove_builtin_skill,
};
use caudra_config::config_file::{
    self, ConfigFileError, global_init_lua_path, project_init_lua_path,
};
use caudra_config::providers::slugify;
use caudra_config::{Config, Feature, FeatureFlags, RawConfig};
use caudra_lua::{PluginHost, ProjectInit, ProjectInitRun, UntrustedInit};
use caudra_providers::Timeouts;
use caudra_providers::provider_accounts::{
    parse_provider_account_overrides, set_process_selection,
};
use caudra_serve::install_hub_choices;
use caudra_storage::paths;
use caudra_storage::provider_accounts::{ProviderAccountSelection, ensure_legacy_auth_migrated};
use caudra_storage::sessions::PermissionMode;
use caudra_storage::{EphemeralRoot, StateDir};
use caudra_ui::SettingsReloader;

use crate::cli::{
    AuthAction, Cli, Command, McpAction, MobileAction, ModelsAction, NodeAction, ServeAction,
    normalize_tool_name,
};
use crate::docs;
use crate::startup::Startup;
use crate::update;

pub use restart::{Finish, migration_probe, restart};
use service::Program;

const INIT_LUA_SKIPPED: &str = "init.lua not loaded, because Lua plugins are experimental and turned off; move its settings to caudra.toml (`caudra config example` lists them all), or set `experimental.lua_plugins = true` in the global caudra.toml and restart Caudra";
const INIT_LUA_UNTRUSTED: &str = "project init.lua not run, because these exact files are not trusted; read .caudra/init.lua, .caudra/lua/ and .caudra/plugin.toml, then trust them with /init-lua trust in the TUI";
/// Enough of a digest for the user to tell two versions apart.
const SHORT_DIGEST_LEN: usize = 12;
const FEATURES_CHANGED: &str =
    "the [experimental] table in the global caudra.toml changed; restart Caudra to apply it";
const PROVIDER_ACCOUNT_ENV: &str = "CAUDRA_ACCOUNT";
/// Comes first on the command line `caudra serve` starts a session host
/// with, before Serve's own.
pub const SESSION_HOLDER_COMMAND: &str = "__session-holder";
/// Holds the process generation `caudra serve` gave the session host it
/// started. Only with the command above does a process run as that host,
/// so a command the host runs, which inherits it, runs as itself.
pub const SESSION_HOLDER_ENV: &str = "CAUDRA_SESSION_HOLDER";
const NOT_A_SESSION_HOLDER: &str =
    "__session-holder runs only as a session host that caudra serve starts";

/// Guards a command hands back because work they guard may outlive it:
/// `main` drops them last, after the final telemetry and log flushes.
#[derive(Default)]
pub struct HeldToExit(Vec<Box<dyn Any>>);

impl HeldToExit {
    pub fn hold(&mut self, guard: impl Any) {
        self.0.push(Box::new(guard));
    }
}

/// `CAUDRA_ACCOUNT` first, so a `--account` for the same provider wins. Both
/// hold for this process only.
fn apply_provider_account_overrides(flags: &[(String, ProviderAccountSelection)]) -> Result<()> {
    let from_env = match env::var(PROVIDER_ACCOUNT_ENV) {
        Ok(specs) => parse_provider_account_overrides(&specs)
            .with_context(|| format!("invalid {PROVIDER_ACCOUNT_ENV}"))?,
        Err(_) => Vec::new(),
    };
    for (provider, selection) in from_env.into_iter().chain(flags.iter().cloned()) {
        set_process_selection(&provider, Some(selection));
    }
    Ok(())
}

fn measurement_settings(startup: &Startup) -> Result<(bool, Duration, bool)> {
    let models = layer_global_settings(startup, |_| Ok(None))?
        .models
        .resolve()?;
    Ok((
        models.measure_speed,
        models.speed_half_life(),
        models.measure_efficiency,
    ))
}

/// Times every model response this process streams and records every turn
/// it finishes, unless the global `[models] measure_speed` or
/// `measure_efficiency` is off.
fn install_measurements(startup: &Startup, storage: StateDir) {
    let (speed, half_life, efficiency) = match measurement_settings(startup) {
        Ok(settings) => settings,
        Err(error) => {
            tracing::warn!(%error, "models not measured: global settings unreadable");
            return;
        }
    };
    if efficiency {
        caudra_agent::efficiency::install(storage.clone());
    }
    if let Err(error) = SpeedModels::new(storage, half_life, speed).install() {
        tracing::warn!(%error, "model speeds not measured: no thread to fit them");
    }
}

fn run_storage(persistent: StateDir, ephemeral: bool) -> Result<(StateDir, Option<EphemeralRoot>)> {
    if !ephemeral {
        return Ok((persistent, None));
    }
    let (storage, root) =
        StateDir::activate_ephemeral(persistent).context("create ephemeral state directory")?;
    Ok((storage, Some(root)))
}

fn permission_mode_seed(config: &Config) -> PermissionMode {
    if config.permissions.yolo || config.always_yolo {
        PermissionMode::Yolo
    } else if config.always_auto {
        PermissionMode::Auto
    } else {
        PermissionMode::Ask
    }
}

/// Every entry point builds its Lua host here, so none can boot a VM the
/// startup policy left off. A disabled host runs no VM, thread, or watchdog.
/// `ui` is set only where the TUI drains the host's UI actions.
fn plugin_host(
    runs_lua: bool,
    registry: Arc<ToolRegistry>,
    session_dir: Option<PathBuf>,
    ui: bool,
) -> Result<PluginHost> {
    if !runs_lua {
        return Ok(PluginHost::disabled());
    }
    PluginHost::for_session(registry, session_dir, ui).context("initialize lua plugin host")
}

/// The Lua host of a command without an interactive UI.
fn cli_plugin_host(cli: &Cli, registry: Arc<ToolRegistry>) -> Result<PluginHost> {
    plugin_host(cli.runs_lua(), registry, None, false)
}

/// What the `init.lua` files contributed to the settings, kept so a reload
/// reads the TOML layers again without running a script.
#[derive(Clone, Default)]
struct LuaLayers {
    global: Option<RawConfig>,
    /// With the directory it was run in, since it belongs to that project only.
    project: Option<(PathBuf, RawConfig)>,
    /// The tools they registered, which the tool lists may name.
    tools: Vec<String>,
    /// The project `init.lua` that did not run because its files are not
    /// trusted, which the TUI offers to trust.
    untrusted_project: Option<UntrustedInit>,
}

enum InitLua<'a> {
    Global(&'a Path),
    Project,
}

/// Layers the ordinary settings, lowest first: the global `caudra.toml`, the
/// global `init.lua`, the project `.caudra/caudra.toml`, then the project
/// `init.lua`. No layer can turn an experiment on: that was settled at
/// startup.
fn layer_settings(
    startup: &Startup,
    cwd: &Path,
    mut init_lua: impl FnMut(InitLua<'_>) -> Result<Option<RawConfig>>,
) -> Result<RawConfig> {
    let mut settings = layer_global_settings(startup, &mut init_lua)?;
    settings.merge(config_file::load_project_config(
        &config_file::project_config_path(cwd),
    )?);
    if let Some(lua) = init_lua(InitLua::Project)? {
        settings.merge(lua);
    }
    Ok(settings)
}

/// The global `caudra.toml`, then the global `init.lua`.
fn layer_global_settings(
    startup: &Startup,
    mut init_lua: impl FnMut(InitLua<'_>) -> Result<Option<RawConfig>>,
) -> Result<RawConfig> {
    let mut settings = RawConfig::default();
    if let Some(config_dir) = &startup.config_dir {
        settings =
            config_file::load_global_config(&config_file::global_config_path(config_dir))?.settings;
        if let Some(lua) = init_lua(InitLua::Global(config_dir))? {
            settings.merge_global(lua);
        }
    }
    Ok(settings)
}

fn load_settings(plugin_host: &PluginHost, startup: &Startup, cwd: &Path) -> Result<RawConfig> {
    load_recorded_settings(plugin_host, startup, cwd).map(|(settings, _)| settings)
}

/// The global layers alone, for a server whose sessions each load their own
/// project's.
fn load_global_settings(plugin_host: &PluginHost, startup: &Startup) -> Result<RawConfig> {
    layer_global_settings(startup, |init| match init {
        InitLua::Global(config_dir) if plugin_host.is_enabled() => plugin_host
            .run_global_init(config_dir)
            .context("run the global init.lua"),
        _ => Ok(None),
    })
}

/// [`layer_settings`], running the `init.lua` layers on a live Lua host and
/// keeping what they returned.
fn load_recorded_settings(
    plugin_host: &PluginHost,
    startup: &Startup,
    cwd: &Path,
) -> Result<(RawConfig, LuaLayers)> {
    let mut layers = LuaLayers::default();
    let settings = layer_settings(startup, cwd, |init| {
        if !plugin_host.is_enabled() {
            return Ok(None);
        }
        Ok(match init {
            InitLua::Global(config_dir) => {
                let lua = plugin_host
                    .run_global_init(config_dir)
                    .context("run the global init.lua")?;
                layers.global.clone_from(&lua);
                lua
            }
            InitLua::Project => match plugin_host
                .run_project_init(cwd, &StateDir::resolve()?)
                .context("run the project init.lua")?
            {
                ProjectInitRun::Ran(lua) => {
                    let lua = lua.map(|lua| *lua);
                    layers.project = lua.clone().map(|lua| (cwd.to_path_buf(), lua));
                    lua
                }
                ProjectInitRun::Untrusted(untrusted) => {
                    layers.untrusted_project = Some(untrusted);
                    None
                }
            },
        })
    })?;
    layers.tools = plugin_host.tool_names();
    Ok((settings, layers))
}

/// The TOML layers as they are now, with the `init.lua` layers `layers`
/// recorded. A project's `init.lua` layer applies in its own directory only.
fn reload_settings(startup: &Startup, cwd: &Path, layers: &LuaLayers) -> Result<RawConfig> {
    layer_settings(startup, cwd, |init| {
        Ok(match init {
            InitLua::Global(_) => layers.global.clone(),
            InitLua::Project => layers
                .project
                .as_ref()
                .filter(|(root, _)| root == cwd)
                .map(|(_, lua)| lua.clone()),
        })
    })
}

/// What a settings load deliberately left out, worded for the user. Finding
/// an `init.lua` only checks that the file exists; nothing reads it.
fn settings_notices(cli: &Cli, cwd: &Path) -> Vec<String> {
    let mut notices = Vec::new();
    if !cli.startup.features.enabled(Feature::LuaPlugins) {
        let skipped: Vec<String> = cli
            .startup
            .config_dir
            .iter()
            .map(|dir| global_init_lua_path(dir))
            .chain([project_init_lua_path(cwd)])
            .filter(|path| path.is_file())
            .map(|path| path.display().to_string())
            .collect();
        if !skipped.is_empty() {
            notices.push(format!("{INIT_LUA_SKIPPED}: {}", skipped.join(", ")));
        }
    }
    if let Some(untrusted) = untrusted_project_init(cli, cwd) {
        notices.push(format!(
            "{INIT_LUA_UNTRUSTED}: {} (sha256 {})",
            untrusted.path.display(),
            &untrusted.digest[..SHORT_DIGEST_LEN]
        ));
    }
    if cli.startup.features_changed() {
        notices.push(FEATURES_CHANGED.to_owned());
    }
    notices
}

/// Reads the project Lua to check its trust, without running any of it. A
/// project whose Lua cannot be read reports nothing here, since the run
/// itself refuses it with the reason.
fn untrusted_project_init(cli: &Cli, cwd: &Path) -> Option<UntrustedInit> {
    if !cli.runs_lua() {
        return None;
    }
    let state_dir = StateDir::resolve().ok()?;
    ProjectInit::read(cwd)
        .ok()
        .flatten()
        .and_then(|init| init.untrusted(&state_dir))
}

/// Settles what only the startup policy decides, once the permissions are
/// loaded, so no settings layer or reload can change it.
fn apply_startup_policy(config: &mut Config, features: FeatureFlags) {
    config.agent.features = features;
}

/// The command-line flags settings are resolved under, apart from `Cli` so a
/// reload while the TUI runs resolves under them again.
#[derive(Clone)]
struct ConfigFlags {
    features: FeatureFlags,
    no_rtk: bool,
    no_snapshots: bool,
    yolo: bool,
    max_turns: Option<u32>,
    allowed_tools: Vec<String>,
    disallowed_tools: Vec<String>,
}

impl ConfigFlags {
    fn of(cli: &Cli) -> Self {
        Self {
            features: cli.startup.features,
            no_rtk: cli.no_rtk,
            no_snapshots: cli.no_snapshots,
            yolo: cli.yolo,
            max_turns: cli.max_turns,
            allowed_tools: cli.allowed_tools.clone(),
            disallowed_tools: cli.disallowed_tools.clone(),
        }
    }
}

/// Resolves the settings in `cwd` again under the same flags, merging the
/// `init.lua` layers recorded at startup rather than running the scripts.
fn settings_reloader(startup: Startup, flags: ConfigFlags, layers: LuaLayers) -> SettingsReloader {
    Arc::new(move |cwd: &Path| {
        let config = reload_settings(&startup, cwd, &layers)
            .and_then(|settings| resolve_config(settings, &flags, &layers.tools, cwd))
            .map_err(|error| format!("{error:#}"))?;
        configure_native_tools(&config);
        Ok(config)
    })
}

/// Every entry point resolves config here, so the CLI tool flags cannot apply
/// in the TUI and silently go missing from `caudra tools`.
fn load_config(plugin_host: &PluginHost, cli: &Cli, cwd: &Path) -> Result<Config> {
    resolve_config(
        load_settings(plugin_host, &cli.startup, cwd)?,
        &ConfigFlags::of(cli),
        &plugin_host.tool_names(),
        cwd,
    )
}

/// `plugin_tools` are the tools Lua plugins registered, which the tool lists
/// may name alongside the built-in and MCP ones.
fn resolve_config(
    settings: RawConfig,
    flags: &ConfigFlags,
    plugin_tools: &[String],
    cwd: &Path,
) -> Result<Config> {
    let mut config = settings
        .into_config_with_plugin_tools(flags.no_rtk, plugin_tools)
        .context("invalid config")?;
    config.storage.snapshots.enabled &= !flags.no_snapshots;
    config.permissions = caudra_config::load_permissions(cwd);
    apply_startup_policy(&mut config, flags.features);

    if flags.yolo || config.always_yolo {
        config.permissions.yolo = true;
    }
    if let Some(max) = flags.max_turns {
        config.agent.max_turns = Some(max);
    }
    if !flags.allowed_tools.is_empty() {
        config.agent.allowed_tools = flags
            .allowed_tools
            .iter()
            .map(|t| normalize_tool_name(t, plugin_tools))
            .collect::<Result<Vec<_>>>()?;
    }
    if !flags.disallowed_tools.is_empty() {
        config.agent.disabled_tools.extend(
            flags
                .disallowed_tools
                .iter()
                .map(|t| normalize_tool_name(t, plugin_tools))
                .collect::<Result<Vec<_>>>()?,
        );
    }
    config.validate()?;
    Ok(config)
}

/// A linked worktree's one-time import of the notes and plans it kept before
/// it shared its main checkout's state. A failure leaves them where they were,
/// so it warns rather than stopping the session.
fn adopt_checkout_state(storage: &StateDir, cwd: &Path) {
    if let Err(error) = caudra_agent::projects::adopt_checkout_state(storage, cwd) {
        tracing::warn!(
            %error,
            cwd = %cwd.display(),
            "could not import a linked worktree's own notes and plans"
        );
    }
}

/// Moves sessions out of the removed worktrees of `cwd`'s repository, saying
/// what moved. A failure leaves them for the next run, so it only warns.
fn reconcile_worktrees(storage: &StateDir, cwd: &Path) -> Vec<String> {
    caudra_storage::worktrees::reconcile(storage, cwd)
        .map(|moved| moved.iter().map(ToString::to_string).collect())
        .unwrap_or_else(|error| {
            tracing::warn!(
                %error,
                cwd = %cwd.display(),
                "could not move sessions back out of removed worktrees"
            );
            Vec::new()
        })
}

/// Native tools read their options from here rather than from config
/// directly, so `caudra-agent` stays free of a config dependency it would
/// otherwise need only for two numbers.
///
/// Installing or removing a builtin skill is how its `plugins.skill` switch
/// takes effect, and not installing one is how an experiment that is off
/// keeps its authoring skill out of sight. The `caudra-plugin-dev` skill is
/// rendered from the live Lua API docs, so only `caudra-lua` can build it,
/// and `caudra-docs` reads the user
/// docs this binary embeds. A terminal host's skill, such as `herdr` or
/// `orca`, exists only inside that host, the one place its CLI reaches a
/// session. `[web]` reaches every local Workcell host's `webfetch` here too,
/// so a reload applies it at once.
fn configure_native_tools(config: &Config) {
    let agent = &config.agent;
    if agent.builtin_skills.plugin_dev && agent.features.enabled(Feature::LuaPlugins) {
        install_builtin_skill(caudra_lua::docs_render::plugin_dev_skill());
    }
    switch_builtin_skill(
        agent.builtin_skills.hooks,
        caudra_agent::hooks::skill::hooks_skill(),
    );
    switch_builtin_skill(
        agent.builtin_skills.apps,
        caudra_agent::apps::skill::app_dev_skill(),
    );
    caudra_agent::apps::configure(
        config.apps,
        agent.shell_env.clone(),
        caudra_workcell::app_transport(),
        config.decisions.clone(),
        caudra_agent::apps::ModelAccess {
            policy: config.provider.model_policy.clone(),
            timeouts: Timeouts {
                connect: config.provider.connect_timeout,
                stream: config.provider.stream_timeout,
            },
        },
        caudra_agent::apps::ToolLists {
            disabled: agent.disabled_tools.clone(),
            allowed: agent.allowed_tools.clone(),
        },
    );
    switch_builtin_skill(agent.builtin_skills.docs, docs::skill());
    switch_builtin_skill(
        agent.builtin_skills.typst,
        caudra_agent::code::typst::skill::typst_skill(),
    );
    switch_builtin_skill(
        agent.builtin_skills.slide_decks,
        caudra_agent::code::drawing::skill::slide_decks_skill(),
    );
    switch_builtin_skill(
        agent.builtin_skills.computers,
        caudra_agent::tools::native::computer::skill::computers_skill(),
    );
    caudra_agent::skill_pack::install_all(&agent.builtin_skills.packs());
    if let Some(skill) = caudra_terminal_host::detect().and_then(|host| host.skill()) {
        install_builtin_skill(host_skill(skill));
    }
    caudra_agent::tools::native::task::set_max_concurrent(agent.task_max_concurrent);
    caudra_workcell::configure_web(&config.web);
    if let (Ok(storage), Ok(cache)) = (StateDir::resolve(), paths::cache_dir()) {
        caudra_agent::tools::native::computer::install(caudra_serve::computer_reach(
            storage.clone(),
        ));
        browser::install(caudra_serve::browser_reach(
            storage,
            agent.browser.executable.clone(),
            cache,
        ));
    }
}

/// A switch turned off on reload removes the skill a session installed earlier.
fn switch_builtin_skill(on: bool, skill: BuiltinSkill) {
    if on {
        install_builtin_skill(skill);
    } else {
        remove_builtin_skill(&skill.name);
    }
}

/// Points the temp-directory variables at Caudra's own scratch directory, so a
/// command's `mktemp`, a build tool's cache, and everything else that honors
/// them land there instead of littering the shared temp root. Workcell's shell
/// clears the child environment and forwards exactly these three names from
/// this process, so writing them here is what reaches a tool call.
///
/// Resolving the scratch path first fixes the process temp root; the variables
/// are written only afterwards, so a later resolution cannot nest the namespace
/// inside itself. A failure leaves them untouched and scratch work returns to
/// the shared temp root, which the environment block still reports accurately.
/// No subscriber exists this early, so the warning is best-effort.
///
/// The directory is keyed to the project the user launched in and stays there
/// for the life of the process. `/cd` cannot move it, because writing the
/// environment once threads exist is exactly what makes `set_var` unsafe.
/// Permission policy answers that by pre-allowing the whole scratch root, so a
/// path handed to the model before a directory change stays writable after one.
///
/// Must run before any thread exists, which is why `dispatch` calls it first.
fn redirect_temp_dir() {
    let scratch = match env::current_dir()
        .and_then(|cwd| caudra_storage::projects::project_scratch_dir(&cwd))
    {
        Ok(scratch) => scratch,
        Err(error) => {
            tracing::warn!(%error, "scratch directory unavailable, leaving the temp directory alone");
            return;
        }
    };
    if env::temp_dir() != scratch {
        for name in scratch::TEMP_DIR_VARS {
            // SAFETY: called before any thread is spawned, so nothing can be
            // reading the environment concurrently.
            unsafe { env::set_var(name, &scratch) };
        }
    }
    scratch::settle(scratch);
}

/// Settings notices for subcommands. A session reports its own once its
/// config is loaded, in the TUI or on stderr.
fn report_settings_notices(cli: &Cli) {
    if !cli.command.as_ref().is_some_and(Command::loads_settings) {
        return;
    }
    let cwd = env::current_dir().unwrap_or_else(|_| ".".into());
    for notice in settings_notices(cli, &cwd) {
        eprintln!("warning: {notice}");
    }
}

/// The startup upgrade's notices for subcommands, on stderr so a protocol on
/// stdout stays clean. The TUI shows its own.
fn report_upgrade_notices(cli: &Cli) {
    if cli.command.is_none() {
        return;
    }
    for notice in cli.startup.upgrade_notices() {
        eprintln!("note: {notice}");
    }
}

/// Refuses in the shell of a session what shows or changes the things of every
/// space. The spaces themselves are never up to an agent. The rest becomes the
/// user's own once this machine has a space besides General.
fn keep_to_owner(command: &Command) -> Result<()> {
    match command {
        Command::Space { .. } => {
            ensure!(env::var_os(SESSION_VARIABLE).is_none(), OWNER_ONLY);
            Ok(())
        }
        Command::Acp { .. }
        | Command::Browser { .. }
        | Command::Computer { .. }
        | Command::Decisions { .. }
        | Command::Memory { .. }
        | Command::Permissions { .. }
        | Command::Project { .. }
        | Command::Serve {
            action: Some(ServeAction::Sessions { .. }),
            ..
        }
        | Command::Skills { .. }
        | Command::Storage { .. } => message::require_owner(&StateDir::resolve()?),
        _ => Ok(()),
    }
}

pub fn dispatch(
    mut cli: Cli,
    startup: Result<Startup, ConfigFileError>,
    held: &mut HeldToExit,
) -> Result<Finish> {
    let tightened = prepare(&mut cli, startup)?;
    cli.command.as_ref().map_or(Ok(()), keep_to_owner)?;
    match cli.command.take() {
        Some(Command::Permissions { action, database }) => {
            if cli.ephemeral {
                return Err(color_eyre::eyre::eyre!(
                    "permission administration requires local persistent storage"
                ));
            }
            permissions::run(action, database)?;
        }
        Some(Command::Decisions { action }) => {
            decisions::run(action, &cli)?;
        }
        Some(Command::Embeddings { action }) => embeddings::run(action, &cli)?,
        Some(Command::Message { action }) => return message::run(action, &cli).map(Finish::Exit),
        Some(Command::Agents { action }) => agents::run(action, &cli)?,
        Some(Command::Commissions { action }) => commissions::run(action, &cli)?,
        Some(Command::Memory { action }) => return memory::run(action).map(Finish::Exit),
        Some(Command::Project { action, path, json }) => project::run(action, &path, json, &cli)?,
        Some(Command::Space { json, action }) => space::run(action, json)?,
        Some(Command::Browser { action }) => browser_profiles::run(action, &mut io::stdout())?,
        Some(Command::Computer { node, action }) => {
            return computer::run(action, node, &cli).map(Finish::Exit);
        }
        Some(Command::Auth { action }) => {
            let storage = StateDir::resolve().context("resolve data directory")?;
            match action {
                AuthAction::Login {
                    provider,
                    image: true,
                    ..
                } => images::login(provider.as_deref(), &storage)?,
                AuthAction::Login {
                    provider,
                    embedding: true,
                    ..
                } => embeddings::login(provider.as_deref(), &storage)?,
                AuthAction::Login {
                    provider,
                    method,
                    hostname,
                    name,
                    decision,
                    image: false,
                    embedding: false,
                } => subcmd::auth_login(
                    provider.as_deref(),
                    decision,
                    method,
                    hostname.as_deref(),
                    name,
                    &storage,
                )?,
                AuthAction::Logout {
                    provider,
                    image: true,
                    ..
                } => images::logout(&provider, &storage)?,
                AuthAction::Logout {
                    provider,
                    embedding: true,
                    ..
                } => embeddings::logout(&provider, &storage)?,
                AuthAction::Logout {
                    provider,
                    decision: true,
                    ..
                } => subcmd::decision_logout(&provider, &storage)?,
                AuthAction::Logout {
                    provider,
                    name,
                    all,
                    ..
                } => subcmd::auth_logout(&provider, name, all, &storage)?,
                AuthAction::Status { refresh } => subcmd::auth_status(&storage, refresh)?,
                AuthAction::Use {
                    provider,
                    provider_account,
                } => provider_accounts::use_provider_account(
                    &storage,
                    &slugify(&provider),
                    &provider_account,
                )?,
                AuthAction::Rename { provider, from, to } => {
                    provider_accounts::rename(&storage, &slugify(&provider), &from, &to)?
                }
            }
        }
        Some(Command::Open { files }) => return open::run(&files).map(Finish::Exit),
        Some(Command::Batch(args)) => return batch::run(args, &cli).map(Finish::Exit),
        Some(Command::Index { path }) => {
            subcmd::index(&cli, &path)?;
        }
        Some(Command::Models { jobs, action }) => match action {
            None => subcmd::models(&cli, jobs)?,
            Some(ModelsAction::Refresh) => subcmd::refresh_models(&cli)?,
            Some(ModelsAction::Speed { json, action }) => speed::run(&cli.startup, json, action)?,
        },
        Some(Command::Mcp { action }) => {
            let storage = StateDir::resolve().context("resolve data directory")?;
            match action {
                McpAction::Auth { server } => subcmd::mcp_auth(&server, &storage)?,
                McpAction::Logout { server } => subcmd::mcp_logout(&server, &storage)?,
            }
        }
        #[cfg(windows)]
        Some(Command::Update { rollback: true, .. }) => {
            update::rollback().map_err(|e| color_eyre::eyre::eyre!("{e}"))?;
        }
        Some(Command::Update {
            channel,
            show_script,
            yes,
            ..
        }) => {
            update::update(channel, show_script, yes)
                .map_err(|e| color_eyre::eyre::eyre!("{e}"))?;
        }
        Some(Command::Rollback) => {
            update::rollback().map_err(|e| color_eyre::eyre::eyre!("{e}"))?;
        }
        Some(Command::Acp { login: true, .. }) => {
            let storage = StateDir::resolve().context("resolve data directory")?;
            subcmd::auth_login(None, false, None, None, None, &storage)?;
        }
        Some(Command::Acp {
            model,
            login: false,
        }) => {
            acp::run(model.as_deref(), &cli)?;
        }
        Some(Command::Mobile {
            action: MobileAction::Setup { yes, lan },
        }) => return mobile::setup(yes, lan).map(Finish::Exit),
        Some(Command::Serve {
            action: Some(ServeAction::Install { yes, bind, port }),
            ..
        }) => mobile::install(bind, port, yes)?,
        Some(Command::Serve {
            action: Some(ServeAction::Uninstall),
            ..
        }) => service::uninstall(Program::Serve)?,
        Some(Command::Serve {
            action:
                Some(ServeAction::Pair {
                    node: false,
                    interface,
                }),
            ..
        }) => return serve::pair(interface.as_deref()).map(Finish::Exit),
        Some(Command::Serve {
            action: Some(ServeAction::Pair { node: true, .. }),
            ..
        }) => return serve::pair_node().map(Finish::Exit),
        Some(Command::Serve {
            action: Some(ServeAction::Nodes { action }),
            ..
        }) => return serve::nodes(action).map(Finish::Exit),
        Some(Command::Serve {
            action: Some(ServeAction::Firewall { action }),
            ..
        }) => return hub_firewall::run(action).map(Finish::Exit),
        Some(Command::Serve {
            action: Some(ServeAction::Restart { migrate }),
            ..
        }) => return serve::restart(migrate).map(Finish::Exit),
        Some(Command::Serve {
            action: Some(ServeAction::Sessions { action }),
            ..
        }) => return session_controls::run(action).map(Finish::Exit),
        Some(Command::Serve {
            action: None,
            port,
            bind,
            replace,
            no_startup_link,
            no_open,
        }) => return serve::run(port, bind, replace, no_startup_link, no_open, &cli, held),
        Some(Command::Node {
            action:
                Some(NodeAction::Ask {
                    prompt,
                    directory,
                    session,
                    model,
                    allow_changes,
                }),
            ..
        }) => {
            return node::ask(prompt, directory, session, model, allow_changes).map(Finish::Exit);
        }
        Some(Command::Node {
            action:
                Some(NodeAction::Install {
                    yes,
                    roots,
                    hubs,
                    name,
                }),
            ..
        }) => node::install(roots, hubs, name, yes)?,
        Some(Command::Node {
            action: Some(NodeAction::Uninstall),
            ..
        }) => service::uninstall(Program::Node)?,
        Some(Command::Node {
            action: Some(NodeAction::Restart),
            ..
        }) => return node::restart().map(Finish::Exit),
        Some(Command::Node {
            action: None,
            roots,
            hubs,
            name,
            invitation_file,
            forwarding,
        }) => {
            return node::run(roots, hubs, name, invitation_file, forwarding, &cli, held);
        }
        Some(Command::Link {
            action,
            url,
            label,
            no_manage,
            pair_only,
        }) => {
            let serve = (!pair_only).then_some((&cli, held));
            return link::run(action, url, label.as_deref(), !no_manage, serve);
        }
        Some(Command::Connect {
            action,
            location,
            yes,
        }) => return connect::run(action, location, yes, &cli).map(Finish::Exit),
        Some(Command::Tools {
            enabled_only,
            json,
            names,
            schemas,
        }) => {
            subcmd::tools(&cli, enabled_only, json, names, schemas)?;
        }
        Some(Command::Skills {
            ref name,
            names,
            json,
            dirs,
        }) => {
            subcmd::skills(&cli, name.as_deref(), names, json, dirs)?;
        }
        Some(Command::Config { action }) => return config::run(action).map(Finish::Exit),
        Some(Command::Logs {
            follow,
            level,
            lines,
            json,
        }) => {
            logs::run(follow, level, lines, json)?;
        }
        Some(Command::Storage { action }) => storage::run(action, &cli)?,
        Some(Command::Usage { action }) => usage::run(action)?,
        Some(Command::Prompt {
            variant,
            plan,
            tools,
            names,
        }) => {
            subcmd::prompt(&cli, &variant, plan, tools, names)?;
        }
        None => return tui::run(cli, tightened),
    }
    Ok(ExitCode::SUCCESS.into())
}

/// The command line a session host runs with: Serve's own, which `args`
/// hold behind [`SESSION_HOLDER_COMMAND`], or `None` for any other.
pub fn session_holder_args(args: impl IntoIterator<Item = OsString>) -> Option<Vec<OsString>> {
    let mut args = args.into_iter();
    let program = args.next()?;
    (args.next()? == SESSION_HOLDER_COMMAND).then(|| iter::once(program).chain(args).collect())
}

/// Runs the session host `caudra serve` started with its own command line,
/// set up as that command would be. Refuses to run as anything else, so a
/// build that started it never gets a second server instead.
pub fn dispatch_session_holder(
    mut cli: Cli,
    startup: Result<Startup, ConfigFileError>,
) -> Result<Finish> {
    let launched = cfg!(unix)
        && env::var_os(SESSION_HOLDER_ENV).is_some_and(|generation| !generation.is_empty());
    if !launched || !matches!(cli.command, Some(Command::Serve { action: None, .. })) {
        bail!(NOT_A_SESSION_HOLDER);
    }
    prepare(&mut cli, startup)?;
    #[cfg(unix)]
    let ran = session_holder::run(&cli).map(Finish::Exit);
    #[cfg(not(unix))]
    let ran = Err(color_eyre::eyre::eyre!(NOT_A_SESSION_HOLDER));
    ran
}

/// What every command does before it runs, answering the private
/// directories it tightened.
fn prepare(cli: &mut Cli, startup: Result<Startup, ConfigFileError>) -> Result<Vec<PathBuf>> {
    caudra_storage::paths::check_namespace_override()?;
    cli.startup = match startup {
        Ok(startup) => startup,
        Err(_)
            if cli
                .command
                .as_ref()
                .is_some_and(Command::runs_without_config) =>
        {
            Startup::default()
        }
        Err(error) => return Err(error.into()),
    };
    report_settings_notices(cli);
    // Before anything opens a private file through one of these directories,
    // and before the scratch redirect creates any more of them.
    let tightened = caudra_storage::paths::tighten_private_dirs();
    if cli.incognito {
        apply_provider_account_overrides(&cli.provider_accounts)?;
        return Ok(tightened);
    }
    if !cli
        .command
        .as_ref()
        .is_some_and(Command::upgrades_config_itself)
    {
        cli.startup.upgrade_global_files();
    }
    report_upgrade_notices(cli);
    redirect_temp_dir();
    if let Ok(storage) = StateDir::resolve() {
        if let Some(notice) = ensure_legacy_auth_migrated(&storage) {
            eprintln!("warning: {notice}");
        }
        if let Err(error) = install_hub_choices(&storage) {
            tracing::warn!(%error, "shell commands ignore the hub's own choice of entry per name");
        }
        if !cli.ephemeral {
            install_measurements(&cli.startup, storage);
        }
    }
    apply_provider_account_overrides(&cli.provider_accounts)?;
    Ok(tightened)
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Arc;

    use caudra_agent::apps::skill::app_dev_skill;
    use caudra_agent::code::drawing::skill::slide_decks_skill;
    use caudra_agent::hooks::skill::hooks_skill;
    use caudra_agent::tools::native::computer::skill::computers_skill;
    use caudra_agent::tools::native::skill::{self, BuiltinSkill};
    use caudra_agent::tools::{ToolFilter, ToolRegistry};
    use caudra_config::{Config, Feature, FeatureFlags, RawConfig};
    use caudra_lua::ProjectInit;
    use caudra_storage::sessions::PermissionMode;
    use caudra_storage::{StateDir, init_lua_trust};
    use clap::Parser;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        INIT_LUA_SKIPPED, INIT_LUA_UNTRUSTED, Result, SESSION_HOLDER_COMMAND, cli_plugin_host,
        configure_native_tools, load_config, load_recorded_settings, load_settings,
        permission_mode_seed, session_holder_args, settings_notices,
    };
    use crate::cli::Cli;
    use crate::startup::Startup;

    const GLOBAL_TOML: &str = "config/caudra.toml";
    const GLOBAL_LUA: &str = "config/init.lua";
    const PROJECT_TOML: &str = "project/.caudra/caudra.toml";
    const PROJECT_LUA: &str = "project/.caudra/init.lua";
    const BROKEN_LUA: &str = "error('init.lua ran')";
    const EMPTY_LUA: &str = "-- nothing to set up";
    const TRUSTED_ONLY: &str = "a project init.lua must run only once its files are trusted";
    const LUA_ON: FeatureFlags = FeatureFlags::NONE.with(Feature::LuaPlugins);
    const PLUGIN_TOOL: &str = "probe_tool";
    const CAPITALIZED_PLUGIN_TOOL: &str = "ProbeTool";
    const UNKNOWN_TOOL: &str = "unknown tool";
    const MISSING_TOOL: &str = "no_such_tool";

    fn plugin_tools_lua() -> String {
        [PLUGIN_TOOL, CAPITALIZED_PLUGIN_TOOL]
            .map(|name| {
                format!(
                    "caudra.api.register_tool({{ name = \"{name}\", description = \"probe\", \
                     schema = {{ type = \"object\", properties = {{}} }}, \
                     handler = function() return \"ok\" end }})\n"
                )
            })
            .concat()
    }

    /// Config loaded with a global `init.lua` that registers the plugin tools,
    /// under the flags `args`.
    fn plugin_tool_config(args: &[&str], global_toml: &str) -> Result<Config> {
        let lua = plugin_tools_lua();
        let fixture = Fixture::new(
            LUA_ON,
            &[(GLOBAL_LUA, lua.as_str()), (GLOBAL_TOML, global_toml)],
        );
        let cli = fixture.cli(&[&["caudra"][..], args].concat());
        let mut host = cli_plugin_host(&cli, Arc::new(ToolRegistry::new()))?;
        let config = load_config(&host, &cli, &fixture.project());
        host.shutdown_checked()?;
        config
    }

    /// A global config directory and a project beside it, holding `files`.
    struct Fixture {
        root: TempDir,
        startup: Startup,
    }

    impl Fixture {
        fn new(features: FeatureFlags, files: &[(&str, &str)]) -> Self {
            let root = TempDir::new().unwrap();
            for (path, contents) in files {
                let path = root.path().join(path);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, contents).unwrap();
            }
            fs::create_dir_all(root.path().join("project")).unwrap();
            let startup = Startup {
                features,
                config_dir: Some(root.path().join("config")),
                ..Startup::default()
            };
            Self { root, startup }
        }

        fn project(&self) -> PathBuf {
            self.root.path().join("project")
        }

        fn cli(&self, args: &[&str]) -> Cli {
            let mut cli = Cli::parse_from(args);
            cli.startup = self.startup.clone();
            cli
        }

        /// Trusts the project's `init.lua` as the user would after reading it.
        fn trust_project_init(&self) {
            let init = ProjectInit::read(&self.project()).unwrap().unwrap();
            init_lua_trust::trust(
                &StateDir::resolve().unwrap(),
                &self.project(),
                init.digest(),
            )
            .unwrap();
        }

        fn settings(&self) -> Result<RawConfig> {
            let cli = self.cli(&["caudra"]);
            let mut host = cli_plugin_host(&cli, Arc::new(ToolRegistry::new()))?;
            let settings = load_settings(&host, &self.startup, &self.project());
            host.shutdown_checked()?;
            settings
        }
    }

    #[test]
    fn project_toml_layers_over_global_toml() {
        let fixture = Fixture::new(
            FeatureFlags::NONE,
            &[
                (GLOBAL_TOML, "always_fast = true\n[ui]\nscrollbar = false\n"),
                (PROJECT_TOML, "[ui]\nscrollbar = true\n"),
            ],
        );
        let settings = fixture.settings().unwrap();
        assert_eq!(settings.always_fast, Some(true));
        assert_eq!(settings.ui.scrollbar, Some(true));
    }

    #[test]
    fn each_init_lua_sits_above_its_own_toml() {
        let fixture = Fixture::new(
            LUA_ON,
            &[
                (GLOBAL_TOML, "always_fast = true\n[ui]\nscrollbar = true\n"),
                (
                    GLOBAL_LUA,
                    "caudra.setup({ always_fast = false, ui = { scrollbar = false } })",
                ),
                (PROJECT_TOML, "[ui]\nscrollbar = true\n"),
            ],
        );
        let settings = fixture.settings().unwrap();
        assert_eq!(settings.always_fast, Some(false));
        assert_eq!(settings.ui.scrollbar, Some(true));
    }

    #[test_case(FeatureFlags::NONE, &["caudra"]; "experiment_off")]
    #[test_case(LUA_ON, &["caudra", "--no-plugins"]; "no_plugins_forces_it_off")]
    fn no_init_lua_runs_without_lua(features: FeatureFlags, args: &[&str]) {
        let fixture = Fixture::new(
            features,
            &[(GLOBAL_LUA, BROKEN_LUA), (PROJECT_LUA, BROKEN_LUA)],
        );
        let cli = fixture.cli(args);
        let host = cli_plugin_host(&cli, Arc::new(ToolRegistry::new())).unwrap();
        assert!(!host.is_enabled());
        let config = load_config(&host, &cli, &fixture.project()).unwrap();
        assert_eq!(config.agent.features, features);
    }

    #[test_case(false; "untrusted_is_skipped")]
    #[test_case(true; "trusted_runs")]
    fn a_live_host_runs_only_a_trusted_project_init_lua(trusted: bool) {
        let fixture = Fixture::new(LUA_ON, &[(PROJECT_LUA, BROKEN_LUA)]);
        if trusted {
            fixture.trust_project_init();
        }
        assert_eq!(fixture.settings().is_err(), trusted, "{TRUSTED_ONLY}");
    }

    #[test_case(false, true; "untrusted")]
    #[test_case(true, false; "trusted")]
    fn an_untrusted_project_init_lua_is_reported(trusted: bool, reported: bool) {
        let fixture = Fixture::new(LUA_ON, &[(PROJECT_LUA, EMPTY_LUA)]);
        if trusted {
            fixture.trust_project_init();
        }
        let cli = fixture.cli(&["caudra"]);
        let notices = settings_notices(&cli, &fixture.project());
        assert_eq!(
            notices
                .iter()
                .any(|notice| notice.starts_with(INIT_LUA_UNTRUSTED)),
            reported,
            "{notices:?}"
        );
        let mut host = cli_plugin_host(&cli, Arc::new(ToolRegistry::new())).unwrap();
        let (_, layers) =
            load_recorded_settings(&host, &fixture.startup, &fixture.project()).unwrap();
        host.shutdown_checked().unwrap();
        assert_eq!(layers.untrusted_project.is_some(), reported);
    }

    #[test]
    fn skipped_init_lua_is_reported_without_being_read() {
        let fixture = Fixture::new(
            FeatureFlags::NONE,
            &[(GLOBAL_LUA, BROKEN_LUA), (PROJECT_LUA, BROKEN_LUA)],
        );
        let cli = fixture.cli(&["caudra"]);
        let notices = settings_notices(&cli, &fixture.project());
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(notices[0].starts_with(INIT_LUA_SKIPPED), "{notices:?}");
        assert!(notices[0].contains(GLOBAL_LUA), "{notices:?}");
        assert!(notices[0].contains(PROJECT_LUA), "{notices:?}");
    }

    #[test_case("[experimental]\nlua_plugins = true\n"; "experimental_table")]
    #[test_case("[experimental]\n"; "empty_experimental_table")]
    fn a_project_cannot_opt_in(project: &str) {
        let fixture = Fixture::new(FeatureFlags::NONE, &[(PROJECT_TOML, project)]);
        assert!(fixture.settings().is_err());
    }

    #[test]
    fn configured_auto_seeds_auto_without_an_experiment() {
        let fixture = Fixture::new(FeatureFlags::NONE, &[(GLOBAL_TOML, "always_auto = true\n")]);
        let cli = fixture.cli(&["caudra"]);
        let host = cli_plugin_host(&cli, Arc::new(ToolRegistry::new())).unwrap();
        let config = load_config(&host, &cli, &fixture.project()).unwrap();
        assert_eq!(permission_mode_seed(&config), PermissionMode::Auto);
    }

    #[test_case(PLUGIN_TOOL; "plugin_tool")]
    #[test_case(CAPITALIZED_PLUGIN_TOOL; "plugin_tool_keeps_its_capitals")]
    fn allowed_tools_keeps_a_plugin_tool(tool: &str) {
        let allowed = format!("shell,{tool}");
        let config = plugin_tool_config(&["--allowed-tools", &allowed], "").unwrap();
        assert_eq!(config.agent.allowed_tools, ["shell", tool]);
        assert!(ToolFilter::ceiling_from_config(&config.agent, &[]).matches(tool));
    }

    #[test_case(true; "flag")]
    #[test_case(false; "config")]
    fn a_plugin_tool_can_be_disabled(by_flag: bool) {
        let config = if by_flag {
            plugin_tool_config(&["--disallowed-tools", PLUGIN_TOOL], "")
        } else {
            plugin_tool_config(
                &[],
                &format!("[agent]\ndisabled_tools = [\"{PLUGIN_TOOL}\"]\n"),
            )
        }
        .unwrap();
        assert!(
            config
                .agent
                .disabled_tools
                .iter()
                .any(|tool| tool == PLUGIN_TOOL)
        );
    }

    #[test]
    fn a_plugin_tool_is_unknown_without_plugins() {
        let error = plugin_tool_config(&["--no-plugins", "--allowed-tools", PLUGIN_TOOL], "")
            .err()
            .expect(UNKNOWN_TOOL)
            .to_string();
        assert!(error.contains(UNKNOWN_TOOL), "{error}");
    }

    #[test]
    fn the_unknown_tool_error_lists_plugin_tools() {
        let error = plugin_tool_config(&["--allowed-tools", MISSING_TOOL], "")
            .err()
            .expect(UNKNOWN_TOOL)
            .to_string();
        assert!(error.contains(UNKNOWN_TOOL), "{error}");
        assert!(error.contains(PLUGIN_TOOL), "{error}");
        assert!(error.contains(CAPITALIZED_PLUGIN_TOOL), "{error}");
    }

    #[test_case(false, false, PermissionMode::Ask; "default_ask")]
    #[test_case(true, false, PermissionMode::Auto; "global_auto")]
    #[test_case(false, true, PermissionMode::Yolo; "global_yolo")]
    #[test_case(true, true, PermissionMode::Yolo; "yolo_takes_precedence")]
    fn global_permission_seed(auto: bool, yolo: bool, expected: PermissionMode) {
        let config = RawConfig {
            always_auto: Some(auto),
            always_yolo: Some(yolo),
            ..RawConfig::default()
        }
        .into_config(false)
        .unwrap();
        assert_eq!(permission_mode_seed(&config), expected);
    }

    fn switch_slide_decks(config: &mut Config, on: bool) {
        config.agent.builtin_skills.slide_decks = on;
    }

    fn switch_hooks(config: &mut Config, on: bool) {
        config.agent.builtin_skills.hooks = on;
    }

    fn switch_apps(config: &mut Config, on: bool) {
        config.agent.builtin_skills.apps = on;
    }

    fn switch_computers(config: &mut Config, on: bool) {
        config.agent.builtin_skills.computers = on;
    }

    /// A reload that turns the switch off removes the skill an earlier load installed, and one
    /// that turns it back on installs it again.
    #[test_case(switch_slide_decks, slide_decks_skill ; "slide_decks")]
    #[test_case(switch_hooks, hooks_skill ; "hooks")]
    #[test_case(switch_apps, app_dev_skill ; "apps")]
    #[test_case(switch_computers, computers_skill ; "computers")]
    fn a_skill_switch_installs_and_removes_its_skill(
        switch: fn(&mut Config, bool),
        builtin: fn() -> BuiltinSkill,
    ) {
        let registry = ToolRegistry::new();
        caudra_agent::tools::native::register(&registry).unwrap();
        let name = builtin().name;
        let listed = || {
            skill::refresh(&registry);
            skill::inventory(&registry)
                .iter()
                .any(|entry| entry.name == name)
        };
        let listed_after = [true, false, true].map(|on| {
            let mut config = RawConfig::default().into_config(false).unwrap();
            switch(&mut config, on);
            configure_native_tools(&config);
            listed()
        });
        assert_eq!(listed_after, [true, false, true]);
    }

    #[test_case(&["caudra", SESSION_HOLDER_COMMAND, "--yolo", "serve"], Some(vec!["caudra", "--yolo", "serve"]) ; "leading_marker_is_stripped")]
    #[test_case(&["caudra", "--yolo", SESSION_HOLDER_COMMAND, "serve"], None ; "later_marker_is_an_argument")]
    #[test_case(&["caudra", "serve"], None ; "plain_serve")]
    #[test_case(&["caudra"], None ; "no_arguments")]
    fn only_a_leading_marker_runs_a_session_holder(args: &[&str], expected: Option<Vec<&str>>) {
        let expected: Option<Vec<OsString>> =
            expected.map(|args| args.into_iter().map(OsString::from).collect());

        assert_eq!(
            session_holder_args(args.iter().copied().map(OsString::from)),
            expected
        );
    }
}
