mod accounts;
mod acp;
mod agents;
mod browser_profiles;
mod commissions;
mod config;
mod connect;
mod decisions;
mod embeddings;
mod endpoints;
#[cfg(unix)]
mod held_terminals;
mod images;
mod link;
mod logs;
mod memory;
mod message;
mod mobile;
mod node;
mod open;
mod permissions;
mod prompt;
mod restart;
mod sandbox;
mod sandbox_transfer;
mod serve;
mod service;
mod storage;
mod subcmd;
mod tui;
mod workcell_runtime;
mod worktree;

use std::any::Any;
use std::env;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use color_eyre::Result;
use color_eyre::eyre::Context;

use caudra_agent::tools::ToolRegistry;
use caudra_agent::tools::native::browser;
use caudra_agent::tools::native::skill::{
    BuiltinSkill, host_skill, install_builtin_skill, remove_builtin_skill,
};
use caudra_config::config_file::{
    self, ConfigFileError, global_init_lua_path, project_init_lua_path,
};
use caudra_config::providers::slugify;
use caudra_config::{Config, Feature, FeatureDisabled, FeatureFlags, RawConfig};
use caudra_lua::{PluginHost, ProjectInit, ProjectInitRun, UntrustedInit};
use caudra_providers::accounts::{parse_account_overrides, set_process_selection};
use caudra_storage::accounts::{AccountSelection, ensure_legacy_auth_migrated};
use caudra_storage::paths;
use caudra_storage::sessions::PermissionMode;
use caudra_storage::{EphemeralRoot, StateDir};
use caudra_ui::SettingsReloader;

use crate::cli::{
    AuthAction, Cli, Command, McpAction, MessageAction, MobileAction, ServeAction,
    WorkcellAuthAction, normalize_tool_name,
};
use crate::docs;
use crate::startup::Startup;
use crate::update;

pub use restart::{Finish, restart};

/// The three names Workcell's shell forwards from this process into every
/// command it runs. Windows reads the last two, Unix the first.
const TEMP_DIR_VARS: [&str; 3] = ["TMPDIR", "TMP", "TEMP"];
const INIT_LUA_SKIPPED: &str = "init.lua not loaded, because Lua plugins are experimental and turned off; move its settings to caudra.toml (`caudra config example` lists them all), or set `experimental.lua_plugins = true` in the global caudra.toml and restart Caudra";
const INIT_LUA_UNTRUSTED: &str = "project init.lua not run, because these exact files are not trusted; read .caudra/init.lua, .caudra/lua/ and .caudra/plugin.toml, then trust them with /init-lua trust in the TUI";
/// Enough of a digest for the user to tell two versions apart.
const SHORT_DIGEST_LEN: usize = 12;
const FEATURES_CHANGED: &str =
    "the [experimental] table in the global caudra.toml changed; restart Caudra to apply it";
const ACCOUNT_ENV: &str = "CAUDRA_ACCOUNT";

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
fn apply_account_overrides(flags: &[(String, AccountSelection)]) -> Result<()> {
    let from_env = match env::var(ACCOUNT_ENV) {
        Ok(specs) => {
            parse_account_overrides(&specs).with_context(|| format!("invalid {ACCOUNT_ENV}"))?
        }
        Err(_) => Vec::new(),
    };
    for (provider, selection) in from_env.into_iter().chain(flags.iter().cloned()) {
        set_process_selection(&provider, Some(selection));
    }
    Ok(())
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
/// `init.lua`. A remote workspace has no local project, so it skips both
/// project layers. No layer can turn an experiment on: that was settled at
/// startup.
fn layer_settings(
    startup: &Startup,
    cwd: &Path,
    remote: bool,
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
    if !remote {
        settings.merge(config_file::load_project_config(
            &config_file::project_config_path(cwd),
        )?);
        if let Some(lua) = init_lua(InitLua::Project)? {
            settings.merge(lua);
        }
    }
    Ok(settings)
}

fn load_settings(
    plugin_host: &PluginHost,
    startup: &Startup,
    cwd: &Path,
    remote: bool,
) -> Result<RawConfig> {
    load_recorded_settings(plugin_host, startup, cwd, remote).map(|(settings, _)| settings)
}

/// [`layer_settings`], running the `init.lua` layers on a live Lua host and
/// keeping what they returned.
fn load_recorded_settings(
    plugin_host: &PluginHost,
    startup: &Startup,
    cwd: &Path,
    remote: bool,
) -> Result<(RawConfig, LuaLayers)> {
    let mut layers = LuaLayers::default();
    let settings = layer_settings(startup, cwd, remote, |init| {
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
fn reload_settings(
    startup: &Startup,
    cwd: &Path,
    remote: bool,
    layers: &LuaLayers,
) -> Result<RawConfig> {
    layer_settings(startup, cwd, remote, |init| {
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
fn settings_notices(cli: &Cli, cwd: &Path, remote: bool) -> Vec<String> {
    let mut notices = Vec::new();
    if !cli.startup.features.enabled(Feature::LuaPlugins) {
        let skipped: Vec<String> = cli
            .startup
            .config_dir
            .iter()
            .map(|dir| global_init_lua_path(dir))
            .chain((!remote).then(|| project_init_lua_path(cwd)))
            .filter(|path| path.is_file())
            .map(|path| path.display().to_string())
            .collect();
        if !skipped.is_empty() {
            notices.push(format!("{INIT_LUA_SKIPPED}: {}", skipped.join(", ")));
        }
    }
    if let Some(untrusted) = untrusted_project_init(cli, cwd, remote) {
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
fn untrusted_project_init(cli: &Cli, cwd: &Path, remote: bool) -> Option<UntrustedInit> {
    if remote || !cli.runs_lua() {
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
fn settings_reloader(
    startup: Startup,
    flags: ConfigFlags,
    layers: LuaLayers,
    remote: bool,
) -> SettingsReloader {
    Arc::new(move |cwd: &Path| {
        let config = reload_settings(&startup, cwd, remote, &layers)
            .and_then(|settings| resolve_config(settings, &flags, &layers.tools, cwd, remote))
            .map_err(|error| format!("{error:#}"))?;
        configure_native_tools(&config);
        Ok(config)
    })
}

/// Every entry point resolves config here, so the CLI tool flags cannot apply
/// in the TUI and silently go missing from `caudra tools`.
fn load_config(plugin_host: &PluginHost, cli: &Cli, cwd: &Path, remote: bool) -> Result<Config> {
    resolve_config(
        load_settings(plugin_host, &cli.startup, cwd, remote)?,
        &ConfigFlags::of(cli),
        &plugin_host.tool_names(),
        cwd,
        remote,
    )
}

/// `plugin_tools` are the tools Lua plugins registered, which the tool lists
/// may name alongside the built-in and MCP ones.
fn resolve_config(
    settings: RawConfig,
    flags: &ConfigFlags,
    plugin_tools: &[String],
    cwd: &Path,
    remote: bool,
) -> Result<Config> {
    let mut config = settings
        .into_config_with_plugin_tools(flags.no_rtk, plugin_tools)
        .context("invalid config")?;
    config.storage.snapshots.enabled &= !flags.no_snapshots;
    config.permissions = if remote {
        caudra_config::load_global_permissions()
    } else {
        caudra_config::load_permissions(cwd)
    };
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

/// Notes live outside the project, where every effectful tool would otherwise
/// prompt. Registered under a reserved owner so a plugin reload replaces these
/// rules rather than stacking duplicates.
fn install_native_permission_rules(
    plugin_rules: &caudra_agent::permissions::PluginRuleStore,
    cwd: &Path,
    memory: &caudra_config::MemoryConfig,
) {
    plugin_rules.replace(
        caudra_agent::tools::native::memory::RULE_OWNER,
        caudra_agent::tools::native::memory::permission_rules(cwd, memory),
    );
}

/// A linked worktree's one-time import of the notes and plans it kept before
/// it shared its main checkout's state. A failure leaves them where they were,
/// so it warns rather than stopping the session.
fn adopt_checkout_state(storage: &StateDir, cwd: &Path) {
    if let Err(error) = caudra_storage::projects::adopt_checkout_state(storage, cwd) {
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
    if agent.builtin_skills.automation_dev && agent.features.enabled(Feature::Automations) {
        install_builtin_skill(caudra_agent::automation::skill::automation_dev_skill());
    }
    switch_builtin_skill(agent.builtin_skills.docs, docs::skill());
    switch_builtin_skill(
        agent.builtin_skills.typst,
        caudra_agent::code::typst::skill::typst_skill(),
    );
    switch_builtin_skill(
        agent.builtin_skills.slide_decks,
        caudra_agent::code::drawing::skill::slide_decks_skill(),
    );
    caudra_agent::skill_pack::install_all(&agent.builtin_skills.packs());
    if let Some(skill) = caudra_terminal_host::detect().and_then(|host| host.skill()) {
        install_builtin_skill(host_skill(skill));
    }
    caudra_agent::tools::native::task::set_max_concurrent(agent.task_max_concurrent);
    caudra_workcell::configure_web(&config.web);
    if agent.features.enabled(Feature::Serve)
        && let (Ok(storage), Ok(cache)) = (StateDir::resolve(), paths::cache_dir())
    {
        browser::install(caudra_serve::over_socket_reach(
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
    if env::temp_dir() == scratch {
        return;
    }
    for name in TEMP_DIR_VARS {
        // SAFETY: called before any thread is spawned, so nothing can be
        // reading the environment concurrently.
        unsafe { env::set_var(name, &scratch) };
    }
}

/// Refuses an experiment the invocation names before anything reads its
/// configuration, credentials, stores, or network. Help hides these; this is
/// what stops them running.
fn require_requested_features(cli: &Cli) -> Result<(), FeatureDisabled> {
    let features = cli.startup.features;
    cli.workcell.require_features(features)?;
    if cli.requests_messaging() {
        features.require(Feature::AgentMessaging)?;
    }
    if !cli.automations.is_empty() {
        features.require(Feature::Automations)?;
    }
    match &cli.command {
        Some(
            Command::Sandbox { .. }
            | Command::Auth {
                action: AuthAction::Sandbox { .. },
            },
        ) => features.require(Feature::Sandboxes),
        Some(Command::Auth {
            action: AuthAction::Workcell { .. },
        }) => features.require(Feature::RemoteWorkcell),
        Some(Command::Remote { .. }) if !features.enabled(Feature::Sandboxes) => {
            features.require(Feature::RemoteWorkcell)
        }
        Some(Command::Message {
            action: MessageAction::Check,
        }) => Ok(()),
        Some(Command::Message { .. } | Command::Agents { .. } | Command::Commissions { .. }) => {
            features.require(Feature::AgentMessaging)
        }
        Some(Command::Serve {
            action: Some(ServeAction::Uninstall),
            ..
        }) => Ok(()),
        Some(
            Command::Serve { .. }
            | Command::Node { .. }
            | Command::Link { .. }
            | Command::Memory { .. }
            | Command::Browser { .. },
        ) => features.require(Feature::Serve),
        Some(Command::Connect { .. }) => features
            .require(Feature::Serve)
            .and_then(|()| features.require(Feature::Connect)),
        _ => Ok(()),
    }
}

/// Settings notices for subcommands. A session reports its own once its
/// config is loaded, in the TUI or on stderr.
fn report_settings_notices(cli: &Cli) {
    if !cli.command.as_ref().is_some_and(Command::loads_settings) {
        return;
    }
    let cwd = env::current_dir().unwrap_or_else(|_| ".".into());
    for notice in settings_notices(cli, &cwd, cli.workcell.is_set()) {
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

pub fn dispatch(
    mut cli: Cli,
    startup: Result<Startup, ConfigFileError>,
    held: &mut HeldToExit,
) -> Result<Finish> {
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
    require_requested_features(&cli)?;
    report_settings_notices(&cli);
    // Before anything opens a private file through one of these directories,
    // and before the scratch redirect creates any more of them.
    let tightened = caudra_storage::paths::tighten_private_dirs();
    if !cli
        .command
        .as_ref()
        .is_some_and(Command::upgrades_config_itself)
    {
        cli.startup.upgrade_global_files();
    }
    report_upgrade_notices(&cli);
    redirect_temp_dir();
    if let Ok(storage) = StateDir::resolve() {
        ensure_legacy_auth_migrated(&storage);
    }
    apply_account_overrides(&cli.accounts)?;
    match cli.command.take() {
        Some(Command::Sandbox { action }) => {
            let storage = StateDir::resolve().context("resolve data directory")?;
            sandbox::run(action, &storage, cli.startup.features)?;
        }
        Some(Command::Permissions { action, database }) => {
            if cli.workcell.is_set() || cli.ephemeral {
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
        Some(Command::Memory { action }) => return memory::run(action, &cli).map(Finish::Exit),
        Some(Command::Browser { action }) => browser_profiles::run(action, &mut io::stdout())?,
        Some(Command::Auth { action }) => {
            let storage = StateDir::resolve().context("resolve data directory")?;
            match action {
                AuthAction::Sandbox { action } => sandbox::auth(action, &storage)?,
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
                AuthAction::Use { provider, account } => {
                    accounts::use_account(&storage, &slugify(&provider), &account)?
                }
                AuthAction::Rename { provider, from, to } => {
                    accounts::rename(&storage, &slugify(&provider), &from, &to)?
                }
                AuthAction::Workcell { action } => match action {
                    WorkcellAuthAction::Set { name, stdin } => {
                        subcmd::workcell_credential_set(&name, stdin, &storage)?
                    }
                    WorkcellAuthAction::List => subcmd::workcell_credential_list(&storage)?,
                    WorkcellAuthAction::Delete { name } => {
                        subcmd::workcell_credential_delete(&name, &storage)?
                    }
                },
            }
        }
        Some(Command::Open { files }) => return open::run(&files).map(Finish::Exit),
        Some(Command::Index { path }) => {
            subcmd::index(&cli, &path)?;
        }
        Some(Command::Remote { args }) => subcmd::remote_control(&cli, &args)?,
        Some(Command::Models { jobs, action }) => subcmd::models(&cli, jobs, action.is_some())?,
        Some(Command::Mcp { action }) => {
            let storage = StateDir::resolve().context("resolve data directory")?;
            let runtime = if cli.workcell.is_set() {
                let cwd = std::env::current_dir().unwrap_or_else(|_| ".".into());
                Some(workcell_runtime::WorkcellRuntime::initialize(
                    &cli.workcell,
                    &cwd,
                    &storage,
                    caudra_agent::tools::ToolRegistry::global(),
                    cli.startup.features,
                )?)
            } else {
                None
            };
            match action {
                McpAction::Auth { server } => subcmd::mcp_auth(
                    &server,
                    &storage,
                    runtime.as_ref().is_some_and(|r| r.is_remote()),
                )?,
                McpAction::Logout { server } => subcmd::mcp_logout(&server, &storage)?,
            }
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
        }) => service::uninstall()?,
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
            action: Some(ServeAction::Restart),
            ..
        }) => return serve::restart().map(Finish::Exit),
        Some(Command::Serve {
            action: None,
            port,
            bind,
            replace,
            no_startup_link,
        }) => return serve::run(port, bind, replace, no_startup_link, &cli, held),
        Some(Command::Node {
            roots,
            hubs,
            name,
            invitation_file,
        }) => {
            return node::run(roots, hubs, name, invitation_file, &cli, held).map(Finish::Exit);
        }
        Some(Command::Link {
            action,
            url,
            label,
            no_manage,
        }) => {
            return link::run(action, url, label.as_deref(), !no_manage).map(Finish::Exit);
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
        Some(Command::Storage { action }) => {
            if cli.workcell.is_set() {
                let storage = StateDir::resolve().context("resolve data directory")?;
                let cwd = std::env::current_dir().unwrap_or_else(|_| ".".into());
                let runtime = workcell_runtime::WorkcellRuntime::initialize(
                    &cli.workcell,
                    &cwd,
                    &storage,
                    caudra_agent::tools::ToolRegistry::global(),
                    cli.startup.features,
                )?;
                if runtime.is_remote() {
                    return Err(color_eyre::eyre::eyre!(
                        "storage and snapshot commands are disabled for remote Workcell sessions"
                    ));
                }
            }
            storage::run(action, &cli)?;
        }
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

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Arc;

    use caudra_agent::code::drawing::skill::slide_decks_skill;
    use caudra_agent::tools::native::skill;
    use caudra_agent::tools::{ToolFilter, ToolRegistry};
    use caudra_config::{Config, Feature, FeatureDisabled, FeatureFlags, RawConfig};
    use caudra_lua::ProjectInit;
    use caudra_storage::sessions::PermissionMode;
    use caudra_storage::{StateDir, init_lua_trust};
    use clap::Parser;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        INIT_LUA_SKIPPED, INIT_LUA_UNTRUSTED, Result, cli_plugin_host, configure_native_tools,
        load_config, load_recorded_settings, load_settings, permission_mode_seed,
        require_requested_features, settings_notices,
    };
    use crate::cli::Cli;
    use crate::startup::Startup;

    const MESSAGING_NAME: &str = "ci-watcher";
    const MESSAGING_TOPIC: &str = "ci.**";
    const MESSAGING_GROUP: &str = "reviewers";
    const AUTOMATION_ARMING: &str = r#"goal-chain={"goals":["The login tests pass"]}"#;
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
        let config = load_config(&host, &cli, &fixture.project(), false);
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

        fn settings(&self, remote: bool) -> Result<RawConfig> {
            let cli = self.cli(&["caudra"]);
            let mut host = cli_plugin_host(&cli, Arc::new(ToolRegistry::new()))?;
            let settings = load_settings(&host, &self.startup, &self.project(), remote);
            host.shutdown_checked()?;
            settings
        }
    }

    #[test_case(false, Some(true); "local_project_wins")]
    #[test_case(true, Some(false); "remote_skips_the_project")]
    fn project_toml_layers_over_global_toml(remote: bool, scrollbar: Option<bool>) {
        let fixture = Fixture::new(
            FeatureFlags::NONE,
            &[
                (GLOBAL_TOML, "always_fast = true\n[ui]\nscrollbar = false\n"),
                (PROJECT_TOML, "[ui]\nscrollbar = true\n"),
            ],
        );
        let settings = fixture.settings(remote).unwrap();
        assert_eq!(settings.always_fast, Some(true));
        assert_eq!(settings.ui.scrollbar, scrollbar);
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
        let settings = fixture.settings(false).unwrap();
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
        let config = load_config(&host, &cli, &fixture.project(), false).unwrap();
        assert_eq!(config.agent.features, features);
    }

    #[test_case(false, false, false; "untrusted_local_is_skipped")]
    #[test_case(false, true, true; "trusted_local_runs")]
    #[test_case(true, true, false; "remote_skips_the_project")]
    fn a_live_host_runs_only_a_trusted_project_init_lua(remote: bool, trusted: bool, runs: bool) {
        let fixture = Fixture::new(LUA_ON, &[(PROJECT_LUA, BROKEN_LUA)]);
        if trusted {
            fixture.trust_project_init();
        }
        assert_eq!(fixture.settings(remote).is_err(), runs, "{TRUSTED_ONLY}");
    }

    #[test_case(false, true; "untrusted")]
    #[test_case(true, false; "trusted")]
    fn an_untrusted_project_init_lua_is_reported(trusted: bool, reported: bool) {
        let fixture = Fixture::new(LUA_ON, &[(PROJECT_LUA, EMPTY_LUA)]);
        if trusted {
            fixture.trust_project_init();
        }
        let cli = fixture.cli(&["caudra"]);
        let notices = settings_notices(&cli, &fixture.project(), false);
        assert_eq!(
            notices
                .iter()
                .any(|notice| notice.starts_with(INIT_LUA_UNTRUSTED)),
            reported,
            "{notices:?}"
        );
        let mut host = cli_plugin_host(&cli, Arc::new(ToolRegistry::new())).unwrap();
        let (_, layers) =
            load_recorded_settings(&host, &fixture.startup, &fixture.project(), false).unwrap();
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
        let notices = settings_notices(&cli, &fixture.project(), false);
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(notices[0].starts_with(INIT_LUA_SKIPPED), "{notices:?}");
        assert!(notices[0].contains(GLOBAL_LUA), "{notices:?}");
        assert!(notices[0].contains(PROJECT_LUA), "{notices:?}");
        let remote = settings_notices(&cli, &fixture.project(), true);
        assert!(!remote[0].contains(PROJECT_LUA), "{remote:?}");
    }

    #[test_case("[experimental]\nautomations = true\n"; "experimental_table")]
    #[test_case("[experimental]\n"; "empty_experimental_table")]
    fn a_project_cannot_opt_in(project: &str) {
        let fixture = Fixture::new(FeatureFlags::NONE, &[(PROJECT_TOML, project)]);
        assert!(fixture.settings(false).is_err());
    }

    #[test]
    fn configured_auto_seeds_auto_without_an_experiment() {
        let fixture = Fixture::new(FeatureFlags::NONE, &[(GLOBAL_TOML, "always_auto = true\n")]);
        let cli = fixture.cli(&["caudra"]);
        let host = cli_plugin_host(&cli, Arc::new(ToolRegistry::new())).unwrap();
        let config = load_config(&host, &cli, &fixture.project(), false).unwrap();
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

    #[test_case(FeatureFlags::NONE, &["--name", MESSAGING_NAME], false; "name_experiment_off")]
    #[test_case(FeatureFlags::NONE.with(Feature::AgentMessaging), &["--name", MESSAGING_NAME], true; "name_experiment_on")]
    #[test_case(FeatureFlags::NONE, &["--topic", MESSAGING_TOPIC], false; "topic_experiment_off")]
    #[test_case(FeatureFlags::NONE.with(Feature::AgentMessaging), &["--topic", MESSAGING_TOPIC], true; "topic_experiment_on")]
    #[test_case(FeatureFlags::NONE, &["--receive-broadcasts"], false; "broadcasts_experiment_off")]
    #[test_case(FeatureFlags::NONE.with(Feature::AgentMessaging), &["--receive-broadcasts"], true; "broadcasts_experiment_on")]
    #[test_case(FeatureFlags::NONE, &["--group", MESSAGING_GROUP], false; "group_experiment_off")]
    #[test_case(FeatureFlags::NONE.with(Feature::AgentMessaging), &["--group", MESSAGING_GROUP], true; "group_experiment_on")]
    #[test_case(FeatureFlags::NONE, &["message", "log"], false; "message_command_experiment_off")]
    #[test_case(FeatureFlags::NONE.with(Feature::AgentMessaging), &["message", "log"], true; "message_command_experiment_on")]
    #[test_case(FeatureFlags::NONE, &["message", "check"], true; "setup_check_experiment_off")]
    fn messaging_flags_require_the_experiment(
        features: FeatureFlags,
        flags: &[&str],
        allowed: bool,
    ) {
        let mut cli = Cli::parse_from(["caudra"].iter().chain(flags));
        cli.startup.features = features;
        assert_eq!(
            require_requested_features(&cli)
                .err()
                .map(|FeatureDisabled(feature)| feature),
            (!allowed).then_some(Feature::AgentMessaging)
        );
    }

    #[test_case(FeatureFlags::NONE, false; "experiment_off")]
    #[test_case(FeatureFlags::NONE.with(Feature::Automations), true; "experiment_on")]
    fn automation_flag_requires_the_experiment(features: FeatureFlags, allowed: bool) {
        let mut cli = Cli::parse_from(["caudra", "--automation", AUTOMATION_ARMING]);
        cli.startup.features = features;
        assert_eq!(
            require_requested_features(&cli)
                .err()
                .map(|FeatureDisabled(feature)| feature),
            (!allowed).then_some(Feature::Automations)
        );
    }

    #[test_case(FeatureFlags::NONE, &["serve"], false; "serve_experiment_off")]
    #[test_case(FeatureFlags::NONE.with(Feature::Serve), &["serve"], true; "serve_experiment_on")]
    #[test_case(FeatureFlags::NONE, &["serve", "pair"], false; "pair_experiment_off")]
    #[test_case(FeatureFlags::NONE.with(Feature::Serve), &["serve", "pair"], true; "pair_experiment_on")]
    fn serve_requires_the_experiment(features: FeatureFlags, args: &[&str], allowed: bool) {
        let mut cli = Cli::parse_from(["caudra"].iter().chain(args));
        cli.startup.features = features;
        assert_eq!(
            require_requested_features(&cli)
                .err()
                .map(|FeatureDisabled(feature)| feature),
            (!allowed).then_some(Feature::Serve)
        );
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

    fn slide_decks_config(on: bool) -> Config {
        let mut config = RawConfig::default().into_config(false).unwrap();
        config.agent.builtin_skills.slide_decks = on;
        config
    }

    /// A reload that turns the switch off removes the skill an earlier load installed, and one
    /// that turns it back on installs it again.
    #[test]
    fn the_slide_decks_switch_installs_and_removes_its_skill() {
        let registry = ToolRegistry::new();
        caudra_agent::tools::native::register(&registry, FeatureFlags::all()).unwrap();
        let name = slide_decks_skill().name;
        let listed = || {
            skill::refresh(&registry);
            skill::inventory(&registry)
                .iter()
                .any(|entry| entry.name == name)
        };
        let listed_after = [true, false, true].map(|on| {
            configure_native_tools(&slide_decks_config(on));
            listed()
        });
        assert_eq!(listed_after, [true, false, true]);
    }
}
