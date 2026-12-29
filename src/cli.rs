use std::ffi::OsString;
use std::net::{IpAddr, Ipv4Addr};
use std::num::NonZeroU32;
use std::path::PathBuf;

use clap::builder::{PossibleValue, PossibleValuesParser, TypedValueParser};
use clap::parser::ValueSource;
use clap::{
    Arg, ArgGroup, Args, Command as ClapCommand, CommandFactory, Error as CliError, FromArgMatches,
    Parser, Subcommand, ValueEnum, error::ErrorKind, value_parser,
};
use color_eyre::Result;
use color_eyre::eyre::bail;
use serde_json::Value;

use caudra_agent::peers::script::{DEFAULT_LABEL, parse_label};
use caudra_agent::peers::topics::{parse_pattern, parse_topic};
use caudra_agent::peers::{parse_group, parse_handle, parse_handle_address};
use caudra_config::browser::FilterList;
use caudra_config::connect::{LOCATION_CHOICES, LocationChoice};
use caudra_config::files::{self, ConfigFile};
use caudra_config::limits::LimitPart;
use caudra_config::{ComputersConfig, Feature, LinkService, is_disableable_tool, valid_tool_names};
use caudra_providers::provider_accounts::parse_provider_account_override;
use caudra_serve::{BUILD_PORT, LOCALHOST, NodeLabel};
use caudra_storage::computers::FirewallProfileId;
use caudra_storage::id::{
    AgentId, CommissionId, ComputerId, MailTokenId, NodeId, SessionId, SubscriptionId,
};
use caudra_storage::mail_events::EventKind;
use caudra_storage::mail_ingress::TokenPolicy;
use caudra_storage::messages::{
    MAX_ATTEMPTS, MAX_BACKLOG, MAX_COMMISSION_PAGE, MAX_CONCURRENCY, WorkState, check_request_key,
};
use caudra_storage::provider_accounts::{ProviderAccountName, ProviderAccountSelection};
use caudra_storage::retention::{Duration as RetentionDuration, GroupBy, KeepPolicy};
use caudra_storage::sessions::PermissionMode;
use caudra_storage::spaces::limits::{BLOCKED, Budget, BudgetPeriod, READ_ONLY_COMMANDS};
use caudra_storage::spaces::{ItemKind, PATH_SEPARATOR};
use caudra_storage::usage_merge::{UsageCutoff, UsageSubject};
use caudra_storage::version::UpdateChannel;
use caudra_ui::SessionAddress;

use crate::print::OutputFormat;
use crate::startup::Startup;

const DEFAULT_LOG_LINES: usize = 200;
const DEFAULT_MESSAGE_LIMIT: u32 = 20;
const MAX_MESSAGE_LIMIT: i64 = 1000;
const PERMISSION_MODE_CONFLICT: &str = "--auto cannot be used with --yolo";
const INCOGNITO_CONFLICT: &str =
    "--incognito opens an interactive tab. Use it alone or with --model, --account and --space.";
const INCOGNITO_FLAGS: &[&str] = &["incognito", "model", "provider_accounts", "space"];
const BARE_FLAGS: &[&str] = &[
    "bare",
    "print",
    "prompt",
    "images",
    "model",
    "provider_accounts",
    "space",
    "system_prompt",
    "append_system_prompt",
    "effort",
    "thinking",
    "max_thinking_tokens",
    "json_schema",
    "output_format",
    "include_reasoning",
    "dry_run",
    "ephemeral",
];
const BARE_CONFLICT: &str = "--bare sends one request without tools or a session. Use it with --print, --prompt, --image, --model, --account, --space, --system-prompt, --append-system-prompt, --effort, --thinking, --json-schema, --output-format, --include-reasoning and --dry-run only.";
const BARE_STREAM_CONFLICT: &str = "--bare prints one result. Use --output-format text or json.";
const NO_REFERENCE: &str = "this file has no reference";
const NO_LIMIT_PART: &str = "limits have no such part";
const ACP_CONFLICT: &str = "cannot be used with acp";
const AUTOPILOT_FLAG: &str = "--autopilot";
const NAME_NOT_ADDRESS: &str = "--bind takes an IP address, not a name; pass 127.0.0.1 or ::1 for localhost, or 0.0.0.0 for every address";
const IPV4_MAPPED: &str = "is an IPv4 address written as IPv6; pass it as";
const INVALID_TOKEN_ID: &str = "an ingress token id looks like mtk_01m74j70wseejvse8rx38arjz7";
const INVALID_SUBSCRIPTION_ID: &str = "a subscription id looks like sub_01m74j70wseejvse8rx38arjz7";
const INVALID_AGENT_ID: &str = "an agent id looks like agt_01m74j70wseejvse8rx38arjz7";
const EVENT_KINDS: [EventKind; 5] = [
    EventKind::Commission,
    EventKind::CommissionNote,
    EventKind::Topic,
    EventKind::Held,
    EventKind::Undelivered,
];
const INVALID_COMMISSION_ID: &str = "a commission id looks like com_01m74j70wseejvse8rx38arjz7";
const DEFAULT_BATCH_CONCURRENCY: u16 = 4;
const MAX_BATCH_CONCURRENCY: i64 = 64;
const DEFAULT_COMMISSION_LIMIT: u32 = 20;
/// The subcommand group whose help leaves out the session flags, which it accepts and ignores.
const COMPUTER_COMMAND: &str = "computer";
const STAGE_NODE_CONFLICT: &str =
    "Run --stage-node and --download-node on the machine that hosts the computers, without --node.";
const COMPUTER_PATH_SEPARATOR: char = ':';
const INVALID_FIREWALL_TARGET: &str = "Use ID:BOOT:REVISION from `computer firewall list`.";
const INVALID_FIREWALL_PROFILE: &str = "Use a profile ID from `computer firewall list`.";
const MACHINE_PROFILE_FORMAT: &str = "Use NODE:NAME: a machine's label, node id, or self, then the name `computer firewall list` shows.";
/// The one character besides lowercase letters and digits that a computer name holds.
const COMPUTER_NAME_SEPARATOR: char = '-';
/// What clears a value of a space.
const NONE: &str = "none";
const INVALID_BUDGET: &str = "write a budget as 20/day in dollars, \"5000000 tokens/week\", or none; the period is day, week, or month";
const TOKENS_SUFFIX: &str = "tokens";
const DEFAULT_HOME_GIB: u32 = 8;
const DEFAULT_DISPOSABLE_MINUTES: u32 = 60;
const MAX_COMMISSION_LIMIT: i64 = MAX_COMMISSION_PAGE as i64;

#[derive(Clone, ValueEnum, Default)]
pub enum PromptVariant {
    #[default]
    System,
    Research,
    General,
}

#[derive(Clone, ValueEnum, Default)]
pub enum InputFormat {
    #[default]
    Text,
    StreamJson,
}

#[derive(Clone, Copy, ValueEnum, Default)]
#[value(rename_all = "lower")]
pub enum LogLevel {
    Trace,
    Debug,
    #[default]
    Info,
    Warn,
    Error,
}

impl From<LogLevel> for caudra_storage::log::record::Level {
    fn from(level: LogLevel) -> Self {
        match level {
            LogLevel::Trace => Self::Trace,
            LogLevel::Debug => Self::Debug,
            LogLevel::Info => Self::Info,
            LogLevel::Warn => Self::Warn,
            LogLevel::Error => Self::Error,
        }
    }
}

#[derive(Parser)]
#[command(
    name = "caudra",
    version,
    about = "The agent harness and meta harness for developers, knowledge workers, and agents"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,

    /// Non-interactive mode. Runs the prompt and exits. Compatible with Claude Code's --print flag
    #[arg(short, long)]
    pub print: bool,

    /// With --print, send one request that holds only --system-prompt and the prompt: no tools, MCP servers, instruction files, memory, skills or session
    #[arg(long, requires = "print")]
    pub bare: bool,

    /// Initial message. Combined with piped stdin when both are present
    #[arg(long, value_name = "TEXT", allow_hyphen_values = true)]
    pub prompt: Option<String>,

    /// Store session data in a temporary directory removed when Caudra exits
    #[arg(long, global = true)]
    pub ephemeral: bool,

    #[arg(
        long,
        help = "Open a read-only chat that disappears when you close the tab. Caudra still records usage"
    )]
    pub incognito: bool,

    #[arg(
        long,
        global = true,
        help = "Turn off file change recording and file revert for this run"
    )]
    pub no_snapshots: bool,

    /// Attach an image to the prompt in --print mode as vision content (repeatable)
    #[arg(long = "image", value_name = "PATH")]
    pub images: Vec<PathBuf>,

    /// Model spec (provider/model-id). Defaults to last used model, or claude-opus-4-6
    #[arg(short, long, global = true)]
    pub model: Option<String>,

    /// Use one provider account for this run only, never saved: PROVIDER:NAME or PROVIDER:auto. Repeat for more providers. CAUDRA_ACCOUNT takes the same list, comma-separated, and this flag wins over it
    #[arg(
        long = "account",
        value_name = "PROVIDER:NAME",
        value_parser = parse_provider_account_override,
        global = true
    )]
    pub provider_accounts: Vec<(String, ProviderAccountSelection)>,

    /// Include full turn-by-turn messages in --print output
    #[arg(long)]
    pub verbose: bool,

    /// Work in this space, given by its name, its path such as Acme/Release, or its id. Without it, the project of the folder decides. A resumed session keeps its space
    #[arg(long, value_name = "SPACE")]
    pub space: Option<String>,

    /// Resume the most recent session in this directory
    #[arg(short = 'c', long = "continue")]
    pub continue_session: bool,

    /// Resume a specific session by its ID, in the directory it works in
    #[arg(short = 's', long, alias = "resume")]
    pub session: Option<String>,

    /// Output format for --print mode
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    pub output_format: OutputFormat,

    /// Input format (text or stream-json for SDK mode)
    #[arg(long, value_enum, default_value_t = InputFormat::Text)]
    pub input_format: InputFormat,

    /// Skip loading custom commands from every user and project command directory
    #[arg(long)]
    pub no_commands: bool,

    /// Disable model-facing shell output filtering.
    #[arg(long, global = true)]
    pub no_rtk: bool,

    /// Skip user `init.lua` files (global and project). The Lua host stays
    /// up and every built-in tool is native, so nothing else is lost. Use
    /// this to recover from a broken `init.lua` or keymap override. Only Lua
    /// `init.lua` files are affected; `permissions.toml`, custom commands,
    /// and env files load as usual.
    #[arg(long, global = true)]
    pub no_plugins: bool,

    /// Skip all permission prompts (allow everything)
    #[arg(
        long,
        alias = "dangerously-skip-permissions",
        global = true,
        conflicts_with = "auto"
    )]
    pub yolo: bool,

    /// Run unmatched tool calls automatically while preserving explicit permission prompts
    #[arg(long, global = true, conflicts_with = "yolo")]
    pub auto: bool,

    /// Exit after the agent completes (for automation workflows)
    #[arg(long)]
    pub exit_on_done: bool,

    /// Open the session another node runs, addressed as <node>/<session>, in a tab of its own; repeat for more. Needs a server running on this machine with this state directory
    #[arg(
        long,
        value_name = "NODE/SESSION",
        conflicts_with = "print",
        allow_hyphen_values = true
    )]
    pub attach: Vec<SessionAddress>,

    /// Give the initial session this messaging name instead of one derived from its title or worktree; `peer_` is added when missing, and a new session also takes the name as its title
    #[arg(long, value_name = "NAME", value_parser = parse_handle, conflicts_with = "print")]
    pub name: Option<String>,

    /// Subscribe the initial session to a messaging topic pattern, kept across resumes; repeat for more
    #[arg(long = "topic", value_name = "PATTERN", value_parser = parse_pattern, conflicts_with = "print")]
    pub topics: Vec<String>,

    /// Make the initial session a member of an existing consumer group, kept across resumes; repeat for more
    #[arg(long = "group", value_name = "NAME", value_parser = parse_group, conflicts_with = "print")]
    pub groups: Vec<String>,

    /// Let broadcast messages reach the initial session, kept across resumes
    #[arg(long, conflicts_with = "print")]
    pub receive_broadcasts: bool,

    /// Engage autopilot in the initial session, which answers prompts, questions and plans until its goal is met. With a `/goal <condition>` prompt, autopilot owns that goal
    #[arg(long)]
    pub autopilot: bool,

    /// Pre-approve tools (comma-separated). Accepts PascalCase (Claude Code) or snake_case.
    #[arg(
        long,
        value_delimiter = ',',
        visible_alias = "allowedTools",
        global = true
    )]
    pub allowed_tools: Vec<String>,

    /// Disallowed tools (comma-separated).
    #[arg(
        long,
        value_delimiter = ',',
        visible_alias = "disallowedTools",
        global = true
    )]
    pub disallowed_tools: Vec<String>,

    /// Session ID for SDK mode
    #[arg(long)]
    pub session_id: Option<String>,

    /// Fork the loaded session under a new ID
    #[arg(long)]
    pub fork_session: bool,

    /// Maximum number of agent turns
    #[arg(long)]
    pub max_turns: Option<u32>,

    /// System prompt override
    #[arg(long)]
    pub system_prompt: Option<String>,

    /// Select a user system prompt profile
    #[arg(long, value_name = "NAME", conflicts_with = "system_prompt")]
    pub system_prompt_profile: Option<String>,

    /// Append to system prompt
    #[arg(long)]
    pub append_system_prompt: Option<String>,

    /// Hold the final answer of --print to a JSON Schema: a file, or the schema itself. Most providers take one, custom ones included
    #[arg(long, value_name = "FILE|JSON", requires = "print")]
    pub json_schema: Option<String>,

    /// Reasoning effort of --print: none, minimal, low, medium, high, xhigh or max, as far as the model has the level
    #[arg(long, value_name = "LEVEL", requires = "print")]
    pub effort: Option<String>,

    /// Thinking of --print: an effort level, a budget in tokens, or adaptive, enabled or disabled
    #[arg(long, value_name = "SETTING", requires = "print")]
    pub thinking: Option<String>,

    /// With --bare, add the provider's summary of the model's reasoning to the JSON result
    #[arg(long, requires = "bare")]
    pub include_reasoning: bool,

    /// With --bare, print the request body without sending it
    #[arg(long, requires = "bare")]
    pub dry_run: bool,

    /// Permission mode for SDK
    #[arg(long)]
    pub permission_mode: Option<String>,

    /// Include partial streaming messages in SDK output
    #[arg(long)]
    pub include_partial_messages: bool,

    /// Permission prompt tool (accepted for compatibility but ignored)
    #[arg(long, hide = true)]
    pub permission_prompt_tool: Option<String>,

    /// The thinking budget Claude Code SDK callers pass, which `--thinking` and `--effort` win over.
    #[arg(long, hide = true)]
    pub max_thinking_tokens: Option<u32>,

    // Accepted but ignored, so Claude Code SDK callers don't break.
    #[arg(long, hide = true)]
    pub fallback_model: Option<String>,
    #[arg(long, hide = true)]
    pub settings: Option<String>,
    #[arg(long, hide = true)]
    pub setting_sources: Option<String>,
    #[arg(long, hide = true)]
    pub add_dir: Option<String>,
    #[arg(long, hide = true)]
    pub strict_mcp_config: bool,
    #[arg(long, hide = true)]
    pub include_hook_events: bool,
    #[arg(long, hide = true)]
    pub mcp_config: Option<String>,
    #[arg(long, hide = true)]
    pub tools: Option<String>,
    #[arg(long, hide = true)]
    pub betas: Option<String>,
    #[arg(long, hide = true)]
    pub max_budget_usd: Option<String>,
    #[arg(long, hide = true)]
    pub thinking_display: Option<String>,

    /// Never parsed from arguments: `dispatch` fills it from the global
    /// caudra.toml read before parsing.
    #[arg(skip)]
    pub startup: Startup,
}

impl Cli {
    pub fn parse_validated(args: impl IntoIterator<Item = OsString>) -> Result<Self, CliError> {
        let mut command = Self::parsing_command();
        let mut matches = command.try_get_matches_from_mut(args)?;
        let given_besides = |allowed: &[&str]| {
            matches.subcommand_name().is_some()
                || command.get_arguments().any(|arg| {
                    let id = arg.get_id().as_str();
                    matches.value_source(id) == Some(ValueSource::CommandLine)
                        && !allowed.contains(&id)
                })
        };
        if matches.get_flag("incognito") && given_besides(INCOGNITO_FLAGS) {
            return Err(Self::command().error(ErrorKind::ArgumentConflict, INCOGNITO_CONFLICT));
        }
        if matches.get_flag("bare") && given_besides(BARE_FLAGS) {
            return Err(Self::command().error(ErrorKind::ArgumentConflict, BARE_CONFLICT));
        }
        Self::from_arg_matches_mut(&mut matches)
            .map_err(|error| error.format(&mut Self::command()))?
            .validate()
    }

    /// The command line as parsed: `caudra computer` takes the session flags as every command
    /// does, hidden, since clap leaves a global flag a subcommand has out of it.
    fn parsing_command() -> ClapCommand {
        let root = Self::command();
        let hidden: Vec<Arg> = root
            .get_arguments()
            .filter(|arg| arg.is_global_set())
            .map(|arg| arg.clone().hide(true))
            .collect();
        root.mut_subcommand(COMPUTER_COMMAND, |computer| computer.args(hidden))
    }

    pub fn validate(self) -> Result<Self, CliError> {
        if matches!(
            self.command,
            Some(Command::Computer {
                node: Some(_),
                action: ComputerAction::Update {
                    stage_node: Some(_),
                    ..
                } | ComputerAction::Update {
                    download_node: true,
                    ..
                }
            })
        ) {
            return Err(Self::command().error(ErrorKind::ArgumentConflict, STAGE_NODE_CONFLICT));
        }
        if self.auto && self.yolo {
            return Err(
                Self::command().error(ErrorKind::ArgumentConflict, PERMISSION_MODE_CONFLICT)
            );
        }
        if self.bare && matches!(self.output_format, OutputFormat::StreamJson) {
            return Err(Self::command().error(ErrorKind::ArgumentConflict, BARE_STREAM_CONFLICT));
        }
        if self.autopilot && matches!(self.command, Some(Command::Acp { .. })) {
            return Err(Self::command().error(
                ErrorKind::ArgumentConflict,
                format!("{AUTOPILOT_FLAG} {ACP_CONFLICT}"),
            ));
        }
        Ok(self)
    }

    pub fn permission_mode_override(&self) -> Option<PermissionMode> {
        if self.yolo {
            Some(PermissionMode::Yolo)
        } else if self.auto {
            Some(PermissionMode::Auto)
        } else {
            None
        }
    }

    pub fn warn_ignored_flags(&self) {
        let ignored = [
            (
                "permission-prompt-tool",
                self.permission_prompt_tool.is_some(),
            ),
            ("fallback-model", self.fallback_model.is_some()),
            ("settings", self.settings.is_some()),
            ("setting-sources", self.setting_sources.is_some()),
            ("add-dir", self.add_dir.is_some()),
            ("strict-mcp-config", self.strict_mcp_config),
            ("include-hook-events", self.include_hook_events),
            ("mcp-config", self.mcp_config.is_some()),
            ("tools", self.tools.is_some()),
            ("betas", self.betas.is_some()),
            ("max-budget-usd", self.max_budget_usd.is_some()),
            ("thinking-display", self.thinking_display.is_some()),
        ];
        for (flag, set) in &ignored {
            if *set {
                eprintln!("warning: --{flag} is accepted but ignored");
            }
        }
    }

    pub fn is_sdk_mode(&self) -> bool {
        self.print && matches!(self.input_format, InputFormat::StreamJson)
    }

    /// Whether a launch flag sets up agent messaging for the initial session.
    pub fn requests_messaging(&self) -> bool {
        self.name.is_some()
            || !self.topics.is_empty()
            || !self.groups.is_empty()
            || self.receive_broadcasts
    }

    /// Lua runs only when the global caudra.toml opts in, and `--no-plugins`
    /// still forces it off.
    pub fn runs_lua(&self) -> bool {
        !self.no_plugins && self.startup.features.enabled(Feature::LuaPlugins)
    }
}

fn parse_bind(value: &str) -> Result<IpAddr, String> {
    if value.eq_ignore_ascii_case(LOCALHOST) {
        return Err(NAME_NOT_ADDRESS.to_owned());
    }
    let ip = value
        .parse::<IpAddr>()
        .map_err(|_| NAME_NOT_ADDRESS.to_owned())?;
    match ip {
        IpAddr::V6(mapped) if let Some(ipv4) = mapped.to_ipv4_mapped() => {
            Err(format!("{ip} {IPV4_MAPPED} {ipv4}"))
        }
        ip => Ok(ip),
    }
}

#[derive(Debug, Args)]
pub struct BatchArgs {
    /// One JSON object per line: id and messages, and optionally model, system, json_schema, effort, temperature and seed
    #[arg(value_name = "INPUT")]
    pub input: PathBuf,
    /// Where the answers go, one JSON object per line. An existing file is continued
    #[arg(short, long, value_name = "OUTPUT")]
    pub output: PathBuf,
    /// How many requests to have running per model
    #[arg(long, value_name = "N", default_value_t = DEFAULT_BATCH_CONCURRENCY, value_parser = value_parser!(u16).range(1..=MAX_BATCH_CONCURRENCY))]
    pub concurrency: u16,
    /// JSON Schema for the rows without a json_schema: a file, or the schema itself
    #[arg(long, value_name = "FILE|JSON")]
    pub json_schema: Option<String>,
    /// Reasoning effort for the rows without one: none, minimal, low, medium, high, xhigh or max
    #[arg(long, value_name = "LEVEL")]
    pub effort: Option<String>,
    /// Add the provider's summary of the model's reasoning to every answer
    #[arg(long)]
    pub include_reasoning: bool,
}

#[derive(Debug, PartialEq, Eq, Subcommand)]
pub enum ModelsAction {
    /// Fetch and verify model updates now, even when automatic refresh is disabled
    Refresh,
    /// Show measured inference speeds by endpoint
    #[command(args_conflicts_with_subcommands = true)]
    Speed {
        /// Print the estimates and fitted parameters as JSON
        #[arg(long)]
        json: bool,
        #[command(subcommand)]
        action: Option<SpeedAction>,
    },
}

#[derive(Debug, PartialEq, Eq, Subcommand)]
pub enum SpeedAction {
    /// Delete speed measurements for one endpoint or all endpoints
    #[command(group(ArgGroup::new("target").required(true).args(["endpoint_id", "all"])))]
    Reset {
        /// ID shown by `caudra models speed`
        endpoint_id: Option<i64>,
        /// Delete measurements for all endpoints
        #[arg(long)]
        all: bool,
    },
}

#[derive(Subcommand)]
pub enum Command {
    /// Manage API authentication
    Auth {
        #[command(subcommand)]
        action: AuthAction,
    },
    /// List models, refresh the model file, or inspect inference speeds
    Models {
        #[command(subcommand)]
        action: Option<ModelsAction>,
        /// Show the effective model for every model job
        #[arg(long)]
        jobs: bool,
    },
    /// Send each row of a JSONL file as one request without tools, and write the answers as JSONL
    ///
    /// Running the same command again continues where the output file ends.
    Batch(BatchArgs),
    /// Run the index tool on a file to see how it looks like
    Index { path: String },
    /// Open files as tabs of the page, from a terminal of the Caudra web UI
    Open {
        /// A file to open, relative to the working directory, optionally at
        /// a line and column. Repeat for more
        #[arg(value_name = "PATH[:LINE[:COLUMN]]", required = true)]
        files: Vec<String>,
    },
    /// Manage MCP server authentication
    Mcp {
        #[command(subcommand)]
        action: McpAction,
    },
    /// Update caudra to the latest version
    Update {
        /// Restore the previous binary and licenses
        #[cfg(windows)]
        #[arg(long, conflicts_with_all = ["channel", "show_script", "yes"])]
        rollback: bool,
        #[arg(long, help = "Release channel: auto, stable, or preview")]
        channel: Option<UpdateChannel>,
        #[cfg_attr(
            not(windows),
            arg(help = "Print the checksum-verified installer and ask before running it")
        )]
        #[cfg_attr(
            windows,
            arg(
                help = "Print the verified PowerShell installer for reference and ask before updating in place"
            )
        )]
        #[arg(long)]
        show_script: bool,
        /// Skip the --show-script confirmation
        #[arg(short = 'y', long, hide = true)]
        yes: bool,
        #[arg(long = "no-color", hide = true)]
        _no_color: bool,
    },
    /// Rollback to the previous version
    Rollback,
    /// Run as an ACP (Agent Client Protocol) server over stdio
    Acp {
        /// Model spec (provider/model-id)
        #[arg(short, long)]
        model: Option<String>,
        /// Sign in to a provider interactively instead of serving, as
        /// `caudra auth login` does. Editors run this for terminal sign-in
        #[arg(long)]
        login: bool,
    },
    /// Pair the experimental mobile app with this machine
    Mobile {
        #[command(subcommand)]
        action: MobileAction,
    },
    /// Start this user's Caudra web server, or show the one already running
    #[command(args_conflicts_with_subcommands = true)]
    Serve {
        #[command(subcommand)]
        action: Option<ServeAction>,
        /// Port to listen on; 0 picks a free one
        #[arg(long, default_value_t = BUILD_PORT)]
        port: u16,
        /// Address to listen on: loopback, one of this machine's addresses,
        /// or 0.0.0.0 or :: for every one. Other devices sign in with
        /// `caudra serve pair`
        #[arg(long, value_name = "IP", default_value_t = IpAddr::V4(Ipv4Addr::LOCALHOST), value_parser = parse_bind)]
        bind: IpAddr,
        /// Stop the running server and start this one in its place
        #[arg(long)]
        replace: bool,
        /// Do not mint or print a sign-in link at startup
        #[arg(long)]
        no_startup_link: bool,
        /// Do not open the sign-in link in a browser at startup
        #[arg(long)]
        no_open: bool,
    },
    /// Serve this machine's sessions, files, and terminals to the hubs it
    /// paired with, until stopped
    ///
    /// On a terminal it shows the hubs it links to and reads single keys.
    /// Without one, it prints "Caudra node ready" once it starts. It needs
    /// [link] auto_local = false in caudra.toml unless this machine runs
    /// caudra serve, which it otherwise also dials and waits for. Neither
    /// the state directory nor its parents may be writable by your group or
    /// by others. It stops on SIGINT or SIGTERM
    #[command(args_conflicts_with_subcommands = true)]
    Node {
        #[command(subcommand)]
        action: Option<NodeAction>,
        /// A directory hubs may start sessions in and reach files,
        /// terminals, and browser file URLs under. Repeat for more.
        /// Replaces the roots of this machine's own link limits, but not
        /// those of a hub that manages it. Without either, the current
        /// directory
        #[arg(long = "root", value_name = "DIR")]
        roots: Vec<PathBuf>,
        /// A paired hub to link to, by the id or label caudra link list
        /// prints. Repeat for more. Replaces [link] hubs. Without either, it
        /// links to every paired hub
        #[arg(long = "hub", value_name = "HUB")]
        hubs: Vec<String>,
        #[arg(long = "forward-computer", value_name = "HUB_ID:COMPUTER_ID", value_parser = parse_forwarding, help = "Let this hub enroll the computer, connect to its node, install or restart Caudra in it, and have this machine download Caudra's own Linux build. Repeat for more computers")]
        forwarding: Vec<(NodeId, ComputerId)>,
        /// What a hub lists this machine as when it links for the first
        /// time, the host name by default. A rename on the hub wins
        #[arg(long, value_name = "NAME")]
        name: Option<NodeLabel>,
        /// A file holding the pairing URL caudra serve pair --node printed,
        /// which keeps it out of the process list. Pairs with that hub
        /// first, unless this machine already did and may still link to it
        #[arg(long, value_name = "FILE")]
        invitation_file: Option<PathBuf>,
    },
    /// Pair this machine with a hub, or list, check, and forget the hubs it
    /// paired with
    #[command(args_conflicts_with_subcommands = true)]
    Link {
        #[command(subcommand)]
        action: Option<LinkAction>,
        /// The pairing URL that caudra serve pair --node printed on the hub
        #[arg(value_name = "URL")]
        url: Option<String>,
        /// What caudra link list calls the hub, its address by default
        #[arg(long, requires = "url")]
        label: Option<String>,
        /// Keep this hub from managing this machine. Without it, the hub
        /// manages this machine unless another hub already does
        #[arg(long, requires = "url")]
        no_manage: bool,
        /// Exit once paired, instead of serving the paired hubs as caudra
        /// node does
        #[arg(long, requires = "url")]
        pair_only: bool,
    },
    /// Reach this machine's Caudra server from anywhere through a relay, or
    /// show, turn off, or forget that
    #[command(args_conflicts_with_subcommands = true)]
    Connect {
        #[command(subcommand)]
        action: Option<ConnectAction>,
        /// Relay location. Auto chooses the fastest relay when registering
        #[arg(long, value_parser = PossibleValuesParser::new(LOCATION_CHOICES).try_map(|value| value.parse::<LocationChoice>()))]
        location: Option<LocationChoice>,
        /// Confirm an address change without prompting
        #[arg(long)]
        yes: bool,
    },
    /// Show the rendered system prompt or tool definitions
    Prompt {
        /// Prompt variant: system (default), research, general
        #[arg(value_enum, default_value_t = PromptVariant::System)]
        variant: PromptVariant,
        /// Append the plan mode reminder to the system prompt
        #[arg(long)]
        plan: bool,
        /// Show tool definitions (JSON) instead of prompt text
        #[arg(long)]
        tools: bool,
        /// With --tools: show only tool names, one per line
        #[arg(long, requires = "tools")]
        names: bool,
    },
    /// List every tool with the config and CLI rules applied
    ///
    /// Unrelated to the `--tools` compatibility flag, which is ignored.
    Tools {
        /// Omit the tools that are turned off
        #[arg(long)]
        enabled_only: bool,
        /// Full records as JSON
        #[arg(long, conflicts_with_all = ["names", "schemas"])]
        json: bool,
        /// Tool names only, one per line
        #[arg(long, conflicts_with_all = ["json", "schemas"])]
        names: bool,
        /// The tool definitions as the provider receives them
        #[arg(long, conflicts_with_all = ["json", "names"])]
        schemas: bool,
    },
    /// List every skill with the directory precedence applied
    Skills {
        /// Print one skill's body, exactly as the model receives it
        #[arg(value_name = "NAME", conflicts_with_all = ["names", "json", "dirs"])]
        name: Option<String>,
        /// Skill names only, one per line
        #[arg(long, conflicts_with_all = ["json", "dirs"])]
        names: bool,
        /// Full records as JSON
        #[arg(long, conflicts_with_all = ["names", "dirs"])]
        json: bool,
        /// Every candidate directory: selected, superseded, or missing
        #[arg(long, conflicts_with_all = ["names", "json"])]
        dirs: bool,
    },
    /// Show config files and the settings they take
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Print the structured log
    Logs {
        /// Keep printing new records as they arrive
        #[arg(short, long)]
        follow: bool,
        /// Hide records below this level
        #[arg(short, long, value_name = "LEVEL", default_value = "info")]
        level: LogLevel,
        /// How many records to print before following
        #[arg(short = 'n', long, value_name = "COUNT", default_value_t = DEFAULT_LOG_LINES)]
        lines: usize,
        /// Emit the records as they are stored, one JSON object per line
        #[arg(long)]
        json: bool,
    },
    /// Inspect and maintain session storage
    Storage {
        #[command(subcommand)]
        action: StorageAction,
    },
    /// Move recorded usage from an old provider, account, or model endpoint name to a current one
    Usage {
        #[command(subcommand)]
        action: UsageAction,
    },
    #[command(about = "Manage decision endpoints and inspect the opt-in decision-engine log")]
    Decisions {
        #[command(subcommand)]
        action: DecisionAction,
    },
    #[command(about = "List, switch and test embedding endpoints")]
    Embeddings {
        #[command(subcommand)]
        action: EmbeddingAction,
    },
    #[command(
        about = "Inspect permissions and discover review-only patterns without starting an agent"
    )]
    Permissions {
        #[arg(
            long,
            global = true,
            value_name = "ABSOLUTE_CAUDRA_DB",
            help = "Select an existing canonical caudra.db path; default uses this build's data namespace. Not accepted by audit"
        )]
        database: Option<PathBuf>,
        #[command(subcommand)]
        action: PermissionAction,
    },
    /// Publish, broadcast, send, and read agent messages, and manage consumer groups and ingress tokens, from scripts
    Message {
        #[command(subcommand)]
        action: MessageAction,
    },
    /// Create, edit, pause, resume, retire, and list the persistent agents of this machine's hub
    Agents {
        #[command(subcommand)]
        action: AgentAction,
    },
    /// List, show, approve, reject, guide, and cancel the commissions that agents on this machine's hub request of each other
    Commissions {
        #[command(subcommand)]
        action: CommissionAction,
    },
    /// List the shared memory collections this machine syncs with its hub or nodes (experimental)
    Memory {
        #[command(subcommand)]
        action: MemoryAction,
    },
    /// Show which project a folder belongs to, or manage this machine's project registry
    Project {
        /// Use this directory instead of the working directory
        #[arg(long, global = true, value_name = "DIR", default_value = ".")]
        path: PathBuf,
        /// Print the result as JSON
        #[arg(long, global = true)]
        json: bool,
        #[command(subcommand)]
        action: Option<ProjectAction>,
    },
    /// Group projects into spaces, and limit what the agents in each may use and spend
    Space {
        /// Print the result as JSON
        #[arg(long, global = true)]
        json: bool,
        #[command(subcommand)]
        action: Option<SpaceAction>,
    },
    /// Manage the built-in browser of caudra serve
    Browser {
        #[command(subcommand)]
        action: BrowserAction,
    },
    /// Create, run, and remove Linux VMs on Linux or Apple Silicon Macs
    Computer {
        /// Act on the computers of this linked machine, by its name or id, through the running
        /// `caudra serve` that links it. This machine's computers when left out
        #[arg(long, global = true, value_name = "NODE")]
        node: Option<String>,
        #[command(subcommand)]
        action: ComputerAction,
    },
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum ComputerAction {
    /// List the computers and whether each runs
    List {
        /// Print each computer as a line of JSON
        #[arg(long)]
        json: bool,
    },
    /// Create a computer and start it
    Create {
        /// Lowercase letters, digits and hyphens, starting with a letter
        name: String,
        /// A catalog image id, such as dev-ubuntu, or an image reference, such as ubuntu:24.04
        #[arg(long)]
        image: String,
        /// Virtual CPUs; [computers] cpus when left out
        #[arg(long)]
        cpus: Option<u32>,
        /// Memory in MiB; [computers] memory_mib or what the image recommends, whichever is larger, when left out
        #[arg(long)]
        memory_mib: Option<u32>,
        /// Disk size in GiB; [computers] disk_gib when left out
        #[arg(long)]
        disk_gib: Option<u32>,
        /// What the computer may reach; [computers] network when left out
        #[arg(long, value_enum)]
        network: Option<ComputerNetworkArg>,
        /// Turn off sudo and every other set-user-ID program at each start
        #[arg(long)]
        restrict_admin: bool,
    },
    /// Allow or restrict administrator access. A draft passes the setting to the versions sealed
    /// from it; an independent computer must be stopped
    Admin {
        name: String,
        #[arg(value_enum)]
        access: ComputerAdminArg,
    },
    /// Edit and publish systems, then link computers that keep only /home between starts
    Template {
        /// Print the result as JSON
        #[arg(long, global = true)]
        json: bool,
        #[command(subcommand)]
        action: TemplateCommand,
    },
    #[command(about = "Check and change internet access for computers and shared profiles")]
    Firewall {
        #[arg(long, global = true, help = "Print the result as JSON")]
        json: bool,
        #[command(subcommand)]
        action: FirewallCommand,
    },
    #[command(flatten)]
    Launch(LaunchCommand),
    /// Start a stopped computer. Linked computers boot a fresh system with their own /home
    Start { name: String },
    /// Stop a computer. Linked computers lose all changes outside /home
    Stop { name: String },
    /// Move computers to another machine and remove each original after its transfer succeeds
    Move(TransferArgs),
    /// Copy computers to another machine. Templates become mirrors unless you pass --fork
    Copy {
        #[command(flatten)]
        transfer: TransferArgs,
        /// Name the copy. Requires a single source
        #[arg(long, value_name = "NEW")]
        name: Option<String>,
        /// Copy a template draft into a new template with no published versions
        #[arg(long)]
        fork: bool,
    },
    /// Upgrade the packages of computers as root, and update Caudra in the computers that run its
    /// sessions. A stopped computer starts for its packages and stops again. A
    /// linked computer is updated through its template, which publishes a new version
    Update {
        /// The computers to update
        #[arg(required_unless_present_any = ["all", "stage_node", "download_node"])]
        names: Vec<String>,
        /// Update every computer
        #[arg(long, conflicts_with = "names")]
        all: bool,
        #[arg(
            long,
            value_name = "ARCHIVE",
            requires = "sha256",
            conflicts_with_all = ["names", "all", "restart_followers"],
            help = "Verify and cache a matching Linux Caudra archive on this machine without starting a computer"
        )]
        stage_node: Option<PathBuf>,
        #[arg(
            long,
            conflicts_with_all = ["names", "all", "restart_followers", "stage_node"],
            help = "Download the Linux build of this Caudra version from its release, then verify and cache it on this machine without changing a computer"
        )]
        download_node: bool,
        #[arg(
            long,
            requires = "stage_node",
            value_name = "ID",
            help = "Select this build for a computer enrolled with the local hub. Without --restart-node the computer must be stopped"
        )]
        for_computer: Option<ComputerId>,
        #[arg(
            long,
            requires = "for_computer",
            value_name = "REVISION",
            help = "Repair and restart only the node on a running computer. Pass lifecycle.revision from caudra computer list --json"
        )]
        restart_node: Option<u64>,
        #[arg(
            long,
            requires = "stage_node",
            value_parser = parse_archive_digest,
            help = "Trusted SHA-256 digest of the archive, in hexadecimal"
        )]
        sha256: Option<[u8; 32]>,
        /// After a template publishes a new version, restart its running linked computers
        #[arg(long)]
        restart_followers: bool,
        /// Print the result as JSON
        #[arg(long)]
        json: bool,
    },
    /// List the sessions that ran inside a computer and that this machine keeps, or print one.
    /// They stay readable while the computer is off, and by its ID after it is removed
    Sessions {
        /// The computer's name or ID
        computer: String,
        /// The session to print. Lists the sessions when left out
        session: Option<SessionId>,
        /// Print each session, or the whole transcript, as a line of JSON
        #[arg(long)]
        json: bool,
    },
    /// Change a computer's CPUs, memory or disk, and say when each change takes effect. A
    /// running computer takes what it can now; asks before restarting for the rest. Not with
    /// --node
    Set {
        name: String,
        /// Virtual CPUs
        #[arg(long)]
        cpus: Option<u32>,
        /// Memory in MiB
        #[arg(long)]
        memory_mib: Option<u32>,
        /// Disk size in GiB. A disk only grows
        #[arg(long)]
        disk_gib: Option<u32>,
        /// Restart now. A linked computer loses all changes outside /home
        #[arg(long, conflicts_with = "next_start")]
        restart: bool,
        /// Save what a running computer cannot take while it runs for its next start
        #[arg(long)]
        next_start: bool,
        /// Print what would change and when, changing nothing
        #[arg(long)]
        dry_run: bool,
    },
    /// Remove a computer and its disks, including its private /home
    Rm {
        name: String,
        /// Stop the computer first if it runs
        #[arg(long)]
        stop: bool,
    },
    /// Run a command in a computer and exit with its exit code
    Exec {
        name: String,
        /// The program and its arguments, after `--`
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// Open a shell in a computer. Leave it with `exit`. Not with --node
    Shell { name: String },
    /// Copy a file into or out of a computer, up to 16 MiB. One side is NAME:PATH in the
    /// computer, the other a path on this machine
    Cp {
        #[arg(value_parser = parse_copy_end)]
        source: CopyEnd,
        #[arg(value_parser = parse_copy_end)]
        destination: CopyEnd,
    },
    /// Download the Linux kernel that computers boot
    InstallKernel {
        /// Download without asking
        #[arg(long)]
        yes: bool,
    },
    /// Manage the images computers start from. Not with --node
    Image {
        #[command(subcommand)]
        action: ComputerImageAction,
    },
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum FirewallCommand {
    #[command(about = "Show profiles and each computer's status, ID, boot and firewall revision")]
    List,
    #[command(about = "Show the effective policy and flag duplicate or redundant rules")]
    Review(FirewallPolicy),
    #[command(
        about = "Check a hostname or IP address against a policy without opening a connection"
    )]
    Check {
        destination: String,
        #[arg(long, value_enum, default_value = "tcp")]
        protocol: FirewallProtocol,
        #[arg(long, value_parser = value_parser!(u16).range(1..))]
        port: u16,
        #[command(flatten)]
        input: FirewallPolicy,
    },
    #[command(about = "Replace one computer's policy and detach it from any shared profile")]
    Apply {
        #[command(flatten)]
        target: FirewallComputer,
        #[command(flatten)]
        input: FirewallPolicy,
        #[arg(
            long,
            required = true,
            help = "Allow the connections in the reviewed policy"
        )]
        confirm: bool,
    },
    #[command(about = "Block internet access now and detach this computer from any shared profile")]
    Block(FirewallComputer),
    #[command(about = "Save a shared profile without changing any computers")]
    CreateProfile {
        name: String,
        #[command(flatten)]
        input: FirewallPolicy,
    },
    #[command(about = "Apply a shared profile and follow future changes to it")]
    Attach {
        #[command(flatten)]
        target: FirewallComputer,
        #[command(flatten)]
        profile: FirewallProfileArgs,
        #[arg(
            long,
            required = true,
            help = "Allow the profile to change this computer's internet access"
        )]
        confirm: bool,
    },
    #[command(about = "Replace a profile's policy for every computer that uses it")]
    UpdateProfile {
        #[command(flatten)]
        profile: FirewallProfileArgs,
        #[arg(
            long = "target",
            value_name = "ID:BOOT:REVISION",
            value_parser = parse_firewall_target,
            help = "Repeat for every computer using the profile in `computer firewall list`. Omit only for an unused profile"
        )]
        targets: Vec<FirewallComputer>,
        #[command(flatten)]
        input: FirewallPolicy,
        #[arg(
            long,
            required = true,
            help = "Apply the policy to all reviewed computers"
        )]
        confirm: bool,
    },
    #[command(about = "Keep a profile detached from its hub as this machine's own")]
    KeepProfile {
        #[command(flatten)]
        profile: FirewallProfileArgs,
    },
    #[command(about = "Delete an unused firewall profile")]
    DeleteProfile {
        #[command(flatten)]
        profile: FirewallProfileArgs,
        #[arg(long, required = true, help = "Delete the reviewed profile")]
        confirm: bool,
    },
}

#[derive(Debug, PartialEq, Eq, Clone, ValueEnum)]
pub enum FirewallProtocol {
    Tcp,
    Udp,
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct FirewallPolicy {
    #[arg(
        long,
        help = "Use offline, internet, a JSON policy or versioned presets such as github@1+development@1"
    )]
    pub policy: String,
}

#[derive(Args, Clone, Debug, PartialEq, Eq)]
pub struct FirewallComputer {
    #[arg(help = "Computer ID from `computer firewall list`")]
    pub id: ComputerId,
    #[arg(long, help = "Boot number from the same listing")]
    pub boot: u64,
    #[arg(long, help = "Firewall revision from the same listing")]
    pub revision: u64,
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct FirewallProfileArgs {
    #[arg(long, value_parser = parse_firewall_profile, help = "Profile ID from `computer firewall list`")]
    pub profile: FirewallProfileId,
    #[arg(long, value_parser = value_parser!(u64).range(1..), help = "Profile revision from the same listing")]
    pub profile_revision: u64,
}

fn parse_forwarding(value: &str) -> Result<(NodeId, ComputerId), &'static str> {
    const INVALID: &str = "expected a hub ID and a computer ID separated by a colon";
    let (hub, computer) = value.split_once(':').ok_or(INVALID)?;
    Ok((
        hub.parse().map_err(|_| INVALID)?,
        computer.parse().map_err(|_| INVALID)?,
    ))
}

fn parse_archive_digest(value: &str) -> Result<[u8; 32], &'static str> {
    const INVALID: &str = "expected a SHA-256 digest of 64 hexadecimal digits";
    let mut digest = [0; 32];
    if value.len() != digest.len() * 2 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(INVALID);
    }
    for (index, byte) in digest.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16).map_err(|_| INVALID)?;
    }
    Ok(digest)
}

fn parse_firewall_profile(value: &str) -> Result<FirewallProfileId, &'static str> {
    serde_json::from_str::<FirewallProfileId>(value)
        .ok()
        .filter(|id| id.get() > 0)
        .ok_or(INVALID_FIREWALL_PROFILE)
}

fn parse_firewall_target(value: &str) -> Result<FirewallComputer, &'static str> {
    let (id, rest) = value.split_once(':').ok_or(INVALID_FIREWALL_TARGET)?;
    let (boot, revision) = rest.split_once(':').ok_or(INVALID_FIREWALL_TARGET)?;
    Ok(FirewallComputer {
        id: id.parse().map_err(|_| INVALID_FIREWALL_TARGET)?,
        boot: boot.parse().map_err(|_| INVALID_FIREWALL_TARGET)?,
        revision: revision.parse().map_err(|_| INVALID_FIREWALL_TARGET)?,
    })
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum LaunchCommand {
    #[command(
        about = "Copy a computer's disks, including credentials and installed software, to an independent offline computer"
    )]
    Clone {
        source: String,
        name: String,
        #[arg(
            long,
            help = "Stop a running source first. A linked source then loses changes outside /home"
        )]
        stop: bool,
        #[arg(long, required = true, help = "Confirm the copy of private data")]
        confirm: bool,
    },
    #[command(
        about = "Finish a pending copy, including private data. Use the source ID and revision from `computer list`"
    )]
    RetryClone(CloneRecovery),
    #[command(
        about = "Abandon a pending copy. This resets a linked system or discards the source disposable"
    )]
    DiscardClone(CloneRecovery),
    #[command(about = "Start a fresh disposable. Discard or expiry deletes all its files")]
    Disposable(DisposableArgs),
    #[command(about = "Run a foreground program. Discard its computer on exit or expiry")]
    Run {
        #[command(flatten)]
        launch: DisposableArgs,
        #[arg(
            last = true,
            required = true,
            help = "Program and arguments, after `--`"
        )]
        command: Vec<String>,
    },
    #[command(
        about = "Stop a disposable and keep an independent offline copy of its disks, including credentials"
    )]
    Keep {
        source: String,
        name: String,
        #[arg(
            long,
            required = true,
            help = "Confirm the copy of private data and discard the original after success"
        )]
        confirm: bool,
    },
    #[command(about = "Stop a disposable and delete all its files")]
    Discard {
        name: String,
        #[arg(long, required = true, help = "Confirm deletion of the disposable")]
        confirm: bool,
    },
    #[command(about = "Save one regular file of up to 16 MiB on this machine")]
    Export {
        name: String,
        #[arg(help = "Absolute file path in the computer")]
        path: String,
        #[arg(help = "Local file path, not a directory")]
        destination: PathBuf,
        #[arg(long, help = "Replace an existing destination file")]
        overwrite: bool,
    },
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct CloneRecovery {
    #[arg(help = "Source computer ID from `computer list`")]
    pub source: ComputerId,
    #[arg(long, help = "Source lifecycle revision from that list")]
    pub revision: u64,
    #[arg(
        long,
        required = true,
        help = "Confirm the operation on the pending copy"
    )]
    pub confirm: bool,
}

#[derive(Args, Debug, PartialEq, Eq)]
#[command(group(ArgGroup::new("base").required(true).args(["image", "template"])))]
pub struct DisposableArgs {
    #[arg(
        long,
        requires = "digest",
        help = "Local image ID from `computer template bases`"
    )]
    pub image: Option<String>,
    #[arg(
        long,
        requires = "image",
        help = "The trusted image's full sha256 digest"
    )]
    pub digest: Option<String>,
    #[arg(
        long,
        requires = "version",
        help = "Template ID from `computer template list`"
    )]
    pub template: Option<ComputerId>,
    #[arg(long, requires = "template", value_parser = value_parser!(u32).range(1..), help = "Published version number")]
    pub version: Option<u32>,
    #[arg(long, default_value_t = DEFAULT_DISPOSABLE_MINUTES, value_parser = value_parser!(u32).range(1..), help = "Maximum lifetime in minutes, up to 1440")]
    pub minutes: u32,
    #[arg(
        long,
        default_value = "offline",
        help = "Start with offline, internet, a JSON policy or versioned presets such as github@1+development@1"
    )]
    pub policy: String,
    #[arg(
        long,
        help = "Allow the reviewed destinations from launch, including uploads"
    )]
    pub confirm_network: bool,
    #[arg(
        long,
        requires = "image",
        help = "Turn off sudo and every other set-user-ID program. Template versions keep their own setting"
    )]
    pub restrict_admin: bool,
    #[command(flatten)]
    pub size: TemplateSize,
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct TransferArgs {
    /// Computer names. Use NODE:NAME for a source on a linked machine
    #[arg(required = true, value_name = "NAME")]
    pub names: Vec<String>,
    /// Destination node ID or label, or self for the hub
    #[arg(long, value_name = "NODE")]
    pub to: String,
    /// Approve the transfer without prompting. Required without a terminal
    #[arg(long)]
    pub yes: bool,
    /// Print the result as JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum TemplateCommand {
    /// Mirror a template on another machine and sync future published versions
    Copy {
        /// Template name or NODE:NAME
        name: String,
        /// Destination node ID or label, or self for the hub
        #[arg(long, value_name = "NODE")]
        to: String,
        /// Copy the draft as a new template instead of mirroring published versions
        #[arg(long)]
        fork: bool,
        /// Approve without prompting. Required without a terminal
        #[arg(long)]
        yes: bool,
    },
    /// List a template's mirrors and their sync status
    Mirrors {
        /// Template name or NODE:NAME
        name: String,
        /// Stop syncing to this machine. Its copy stays usable
        #[arg(long, value_name = "NODE")]
        remove: Option<String>,
        /// Approve removal without prompting. Required without a terminal
        #[arg(long, requires = "remove")]
        yes: bool,
    },
    /// List local base images and the digests to check before creating a draft
    Bases,
    /// Show template IDs, revisions, sealed systems, published versions and their users
    List,
    /// Start a private, offline draft. Edit it with `caudra computer shell NAME` or
    /// `caudra computer exec NAME -- sudo -n COMMAND`. Stop it before sealing
    Draft {
        name: String,
        /// Base image ID from `caudra computer template bases`
        #[arg(long)]
        image: String,
        /// The trusted base's full sha256 digest
        #[arg(long)]
        digest: String,
        #[command(flatten)]
        size: TemplateSize,
    },
    /// Start an offline computer. Each start resets everything outside its private /home
    Link {
        name: String,
        /// Template ID from `caudra computer template list`
        #[arg(long)]
        template: ComputerId,
        /// Current published version, or any published version with --pin
        #[arg(long, value_parser = value_parser!(u32).range(1..))]
        version: u32,
        /// Keep using this version instead of following the template on each start
        #[arg(long)]
        pin: bool,
        #[command(flatten)]
        size: TemplateSize,
    },
    /// Capture a stopped draft without /home. Starting the draft again invalidates the candidate
    Seal(TemplateRevision),
    /// Boot a sealed system with a temporary home. Discard it with `caudra computer rm --stop NAME`
    Preview(TemplateSystem),
    /// Publish the exact system you previewed. Running and pinned computers keep their version
    Publish {
        #[command(flatten)]
        candidate: TemplateSystem,
        /// What changed in this version
        #[arg(long)]
        notes: String,
        /// Confirm the system can be shared, including any secrets outside /home.
        /// Followers switch on their next start
        #[arg(long, required = true)]
        confirm: bool,
    },
    /// Switch followers to an earlier version on their next start. This does not revert /home
    Revert {
        #[command(flatten)]
        target: TemplateRevision,
        #[arg(long, value_parser = value_parser!(u32).range(1..))]
        version: u32,
    },
    /// Delete an unreferenced system and its stored disk
    Retire(TemplateSystem),
    /// Use one published version on each new start. Only /home persists
    Pin {
        #[command(flatten)]
        target: LinkedRevision,
        #[arg(long, value_parser = value_parser!(u32).range(1..))]
        version: u32,
    },
    /// Follow the template's current version on each new start. Only /home persists
    Follow(LinkedRevision),
    /// Turn a detached mirror into a template of its own. Its draft starts offline from the
    /// newest version it holds
    MakeIndependent(TemplateRevision),
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct TemplateSize {
    /// Virtual CPUs
    #[arg(long, default_value_t = ComputersConfig::default().cpus)]
    pub cpus: u32,
    /// Memory in MiB
    #[arg(long, default_value_t = ComputersConfig::default().memory_mib)]
    pub memory_mib: u32,
    /// System disk in GiB, excluding /home
    #[arg(long, default_value_t = ComputersConfig::default().disk_gib)]
    pub disk_gib: u32,
    /// Private /home disk in GiB
    #[arg(long, default_value_t = DEFAULT_HOME_GIB)]
    pub home_gib: u32,
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct TemplateRevision {
    /// Template ID from `caudra computer template list`
    pub template: ComputerId,
    /// Template revision from that list
    #[arg(long)]
    pub revision: u64,
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct TemplateSystem {
    #[command(flatten)]
    pub target: TemplateRevision,
    /// Sealed system ID, not a version number
    #[arg(long, value_parser = value_parser!(i64).range(1..))]
    pub system: i64,
}

#[derive(Args, Debug, PartialEq, Eq)]
pub struct LinkedRevision {
    /// Linked computer ID from `caudra computer list`
    pub id: ComputerId,
    /// Computer lifecycle revision from that list, not the template revision
    #[arg(long)]
    pub revision: u64,
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum ComputerImageAction {
    /// Load the images of a `docker save` or OCI layout archive
    Load {
        /// A `.tar` file that `docker save` wrote, or an OCI layout archive
        archive: PathBuf,
        /// Another name for the archive's first image: a catalog image id, such as
        /// desktop-ubuntu, or an image reference. Repeatable
        #[arg(long = "tag")]
        tags: Vec<String>,
    },
}

/// One side of `caudra computer cp`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CopyEnd {
    /// `NAME:PATH`, where NAME could name a computer.
    Computer {
        name: String,
        path: String,
    },
    Here(PathBuf),
}

/// `NAME:PATH` names a path in a computer when NAME has a computer name's characters,
/// otherwise the whole argument is a path on this machine.
fn parse_copy_end(value: &str) -> Result<CopyEnd, String> {
    let in_computer = value
        .split_once(COMPUTER_PATH_SEPARATOR)
        .filter(|(name, path)| {
            name.starts_with(|first: char| first.is_ascii_lowercase())
                && name.chars().all(|character| {
                    character.is_ascii_lowercase()
                        || character.is_ascii_digit()
                        || character == COMPUTER_NAME_SEPARATOR
                })
                && !path.is_empty()
        });
    Ok(match in_computer {
        Some((name, path)) => CopyEnd::Computer {
            name: name.to_owned(),
            path: path.to_owned(),
        },
        None => CopyEnd::Here(PathBuf::from(value)),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ComputerNetworkArg {
    /// The internet, but not this machine or its private networks
    Public,
    /// No network
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ComputerAdminArg {
    /// The image decides. Caudra's images give the ubuntu user passwordless sudo
    Allowed,
    /// Every command runs as the image's user, with sudo and other set-user-ID programs off
    Restricted,
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum BrowserAction {
    /// List the running browsers, with their projects, open tabs, and memory
    List {
        /// Print each browser as a line of JSON
        #[arg(long)]
        json: bool,
    },
    /// Stop running browsers and close their tabs. Cookies and logins stay, and the next use
    /// starts a browser again
    Stop {
        /// Profiles whose browsers to stop, as caudra browser list names them
        #[arg(value_name = "PROFILE", required_unless_present = "all")]
        profiles: Vec<String>,
        /// Stop every browser that caudra browser list shows
        #[arg(long, conflicts_with = "profiles")]
        all: bool,
    },
    /// List, create, delete, or pick the browser profiles that keep cookies and logins
    Profile {
        #[command(subcommand)]
        action: BrowserProfileAction,
    },
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum BrowserProfileAction {
    /// List the named profiles and the projects that use each
    List {
        /// Print each profile as a line of JSON
        #[arg(long)]
        json: bool,
    },
    /// Create a named profile
    Create {
        /// Lowercase letters, digits, - and _
        name: String,
    },
    /// Delete a named profile and its cookies, history, and downloads
    Delete { name: String },
    /// Make a project use a named profile, or its own one when no name is given
    Use {
        name: Option<String>,
        /// A directory in the project; the current directory when left out
        #[arg(long, value_name = "DIR")]
        project: Option<PathBuf>,
    },
    /// Show the filter lists a named profile blocks ads and trackers with, or change them
    Filters {
        name: String,
        /// Add a list: easylist, easyprivacy, an http(s) URL, or an absolute file path
        #[arg(long, value_name = "LIST")]
        add: Vec<FilterList>,
        /// Remove a list
        #[arg(long, value_name = "LIST")]
        remove: Vec<FilterList>,
    },
    /// Show the unpacked extensions a named profile loads, or change them. Its running browser
    /// starts again with its tabs
    Extensions {
        name: String,
        /// Add the extension in this directory, which holds a Manifest V3 manifest.json
        #[arg(long, value_name = "DIR")]
        add: Vec<PathBuf>,
        /// Remove the extension in this directory
        #[arg(long, value_name = "DIR")]
        remove: Vec<PathBuf>,
    },
    /// Import cookies into a profile from another browser or an export
    Cookies {
        #[command(subcommand)]
        action: BrowserCookiesAction,
    },
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum BrowserCookiesAction {
    /// Import the cookies of the domains given, with their subdomains, from a Chrome, Chromium,
    /// Edge or Brave profile directory, a cookies.txt, or a JSON export. Shows how many cookies
    /// each domain has and asks before importing it
    Import {
        /// A named profile; the profile the project uses when left out
        name: Option<String>,
        /// A directory in the project whose profile takes the cookies; the current directory
        /// when left out
        #[arg(long, value_name = "DIR", conflicts_with = "name")]
        project: Option<PathBuf>,
        /// The profile directory, Cookies file, cookies.txt or JSON file to read. It is never
        /// changed
        #[arg(long, value_name = "PATH")]
        from: PathBuf,
        /// Import the cookies of this domain and its subdomains
        #[arg(long = "domain", value_name = "DOMAIN", required = true)]
        domains: Vec<String>,
        /// Import every domain without asking
        #[arg(long)]
        yes: bool,
    },
}

impl Command {
    /// Commands that never read settings, so a broken global caudra.toml
    /// cannot stop an update, a rollback, a look at the logs, the settings
    /// reference that helps fix it, or a file opened from a web terminal.
    pub fn runs_without_config(&self) -> bool {
        matches!(
            self,
            Self::Update { .. }
                | Self::Rollback
                | Self::Logs { .. }
                | Self::Config { .. }
                | Self::Open { .. }
                | Self::Serve {
                    action: Some(ServeAction::Sessions { .. }),
                    ..
                }
        )
    }

    /// `caudra config migrate` upgrades the global files itself, so the one
    /// upgrade every other command runs first cannot rewrite them before a
    /// `--dry-run` shows what would change, and the command reports every
    /// upgrade it made.
    pub fn upgrades_config_itself(&self) -> bool {
        matches!(
            self,
            Self::Config {
                action: ConfigAction::Migrate { .. }
            }
        )
    }

    pub fn loads_settings(&self) -> bool {
        matches!(
            self,
            Self::Batch(_)
                | Self::Index { .. }
                | Self::Models { .. }
                | Self::Acp { .. }
                | Self::Serve { .. }
                | Self::Prompt { .. }
                | Self::Tools { .. }
                | Self::Skills { .. }
                | Self::Storage { .. }
                | Self::Decisions { .. }
                | Self::Message { .. }
                | Self::Computer { .. }
        )
    }
}

#[derive(Subcommand)]
pub enum MessageAction {
    /// Publish to every live session subscribed to a topic
    Publish {
        /// The exact topic, such as ci.failures, or Acme/ci.failures in the space Acme
        #[arg(long, value_name = "TOPIC", value_parser = in_space(parse_topic))]
        topic: String,
        #[command(flatten)]
        message: MessageArgs,
    },
    /// Send to every live session that receives broadcasts. With more than one space, it reaches only those in General, or in the space of the session that runs the command
    Broadcast {
        #[command(flatten)]
        message: MessageArgs,
    },
    /// Send to the live session holding a unique messaging name, or to one session by its id
    Send {
        /// The messaging name, with or without its @, such as builder, or Acme/builder in the space Acme
        #[arg(
            long,
            value_name = "NAME",
            value_parser = address_in_space(parse_handle_address),
            required_unless_present = "to_session",
            conflicts_with = "to_session"
        )]
        to: Option<String>,
        /// The session's id, such as `$CAUDRA_SESSION_ID` in a command the session runs. The
        /// message reaches it under the name it holds when the message goes out
        #[arg(long, value_name = "ID")]
        to_session: Option<SessionId>,
        #[command(flatten)]
        message: MessageArgs,
    },
    /// Print recorded messages, oldest first
    Log {
        /// Only topics this pattern matches, such as ci.*, or Acme/ci.* in the space Acme
        #[arg(long, value_name = "PATTERN", value_parser = in_space(parse_pattern), conflicts_with_all = ["broadcast", "with"])]
        topic: Option<String>,
        /// Only broadcasts
        #[arg(long, conflicts_with = "with")]
        broadcast: bool,
        /// Only direct messages to or from whoever held this messaging name, such as builder, or Acme/builder in the space Acme
        #[arg(long, value_name = "NAME", value_parser = address_in_space(parse_handle_address))]
        with: Option<String>,
        /// How many of the newest messages to print
        #[arg(
            short = 'n',
            long,
            value_name = "COUNT",
            default_value_t = DEFAULT_MESSAGE_LIMIT,
            value_parser = value_parser!(u32).range(1..=MAX_MESSAGE_LIMIT)
        )]
        limit: u32,
        /// One JSON object per message, without session ids
        #[arg(long)]
        json: bool,
    },
    /// Manage consumer groups, which hand each matching topic publication to one member session as work
    Group {
        #[command(subcommand)]
        action: GroupAction,
    },
    /// Inspect consumer group work, and retry, pause, or cancel it
    Work {
        #[command(subcommand)]
        action: WorkAction,
    },
    /// Stop the hub of this machine's server from waking agents or delivering queued mail; it keeps queueing
    Pause,
    /// Let the hub of this machine's server wake agents and deliver the mail it queued again
    Resume,
    /// Manage the ingress tokens that let webhooks post messages to this machine's hub
    Tokens {
        #[command(subcommand)]
        action: TokenAction,
    },
    /// Manage the subscriptions through which a subscribe token streams the hub's mail events
    Subscriptions {
        #[command(subcommand)]
        action: SubscriptionAction,
    },
    /// Check this machine's messaging setup and say how to fix what fails
    Check,
}

#[derive(Subcommand)]
pub enum AgentAction {
    /// List the hub's persistent agents that are not retired
    List {
        /// One JSON object per agent
        #[arg(long)]
        json: bool,
    },
    /// Show one agent, its definition, and its conversation
    Show(AgentTarget),
    /// Create a persistent agent, which wakes on mail into a conversation of its own
    Create {
        /// The messaging name the agent answers to; without one it may reclaim a retired name later
        #[arg(long, value_name = "NAME", value_parser = parse_bare_handle)]
        alias: Option<String>,
        /// The id of the node the agent runs on, as `caudra serve nodes list` prints it; the hub's own by default
        #[arg(long, value_name = "NODE")]
        node: Option<String>,
        /// The absolute directory the agent works in, on its node
        #[arg(long, id = "agent_cwd", value_name = "DIR")]
        cwd: String,
        #[command(flatten)]
        definition: AgentDefinitionArgs,
        /// Create the agent disabled, so it never wakes until enabled
        #[arg(long)]
        disabled: bool,
        /// Print the agent as JSON
        #[arg(long)]
        json: bool,
    },
    /// Change an agent's definition, refused when another change replaced it since it was read
    #[command(group(
        ArgGroup::new("agent_changes")
            .required(true)
            .multiple(true)
            .args(["agent_cwd", "model", "default_model", "agent_profile", "default_profile", "inbound", "ceiling", "max_concurrent", "per_hour", "limits", "no_limits", "enable", "disable"])
    ))]
    Edit {
        #[command(flatten)]
        target: AgentTarget,
        /// The definition revision the change replaces; the current one by default
        #[arg(long, value_name = "N")]
        revision: Option<u32>,
        /// The absolute directory the agent works in, on its node
        #[arg(long, id = "agent_cwd", value_name = "DIR")]
        cwd: Option<String>,
        #[command(flatten)]
        definition: AgentDefinitionArgs,
        /// Run new conversations on the node's default model
        #[arg(long, conflicts_with = "model")]
        default_model: bool,
        /// Open new conversations with the default system prompt profile
        #[arg(long, conflicts_with = "agent_profile")]
        default_profile: bool,
        /// Hold the agent only to the limits of its space
        #[arg(long, conflicts_with = "limits")]
        no_limits: bool,
        /// Let the agent wake again
        #[arg(long, conflicts_with = "disable")]
        enable: bool,
        /// Keep the agent from waking; its mail stays queued
        #[arg(long)]
        disable: bool,
    },
    /// Stop waking the agent; mail to it queues until it is resumed
    Pause(AgentTarget),
    /// Wake the agent again for the mail queued while it was paused
    Resume(AgentTarget),
    /// Retire the agent for good, after which its messaging name refuses mail
    Retire(AgentTarget),
    /// Give a retired messaging name to another agent; senders must then name that agent's id
    Reclaim {
        /// The retired messaging name
        #[arg(value_name = "NAME", value_parser = parse_bare_handle)]
        alias: String,
        /// The id of the retired agent that last answered to the name
        #[arg(long, value_name = "AGENT_ID", value_parser = parse_agent_id)]
        old: AgentId,
        /// The agent that takes the name, by id
        #[arg(long, value_name = "AGENT_ID", value_parser = parse_agent_id)]
        new: AgentId,
        /// Print the agent as JSON
        #[arg(long)]
        json: bool,
    },
}

#[derive(Args)]
pub struct AgentTarget {
    /// The agent's id, or the messaging name it answers to, such as builder, or Acme/builder in the space Acme
    #[arg(value_name = "AGENT", value_parser = address_in_space(parse_agent_name))]
    pub agent: String,
    /// Print the agent as JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Args)]
pub struct AgentDefinitionArgs {
    /// The model spec new conversations run on; the node's default when unset
    #[arg(long, value_name = "SPEC")]
    pub model: Option<String>,
    /// The system prompt profile new conversations open with
    #[arg(long, id = "agent_profile", value_name = "PROFILE")]
    pub profile: Option<String>,
    /// What the agent's conversation does with mail it receives
    #[arg(long, value_name = "POLICY", value_enum)]
    pub inbound: Option<InboundArg>,
    /// The most permissive permission mode the agent's conversation may run in
    #[arg(long, value_name = "MODE", value_enum)]
    pub ceiling: Option<CeilingArg>,
    /// How many wakes of the agent may run at once
    #[arg(long, value_name = "N")]
    pub max_concurrent: Option<NonZeroU32>,
    /// How many wakes of the agent may start in an hour
    #[arg(long, value_name = "N")]
    pub per_hour: Option<NonZeroU32>,
    /// Hold the agent to the limits in this TOML file, or in standard input for -, as well as to those of its space. An empty file is refused; `edit --no-limits` removes the limits
    #[arg(long, value_name = "FILE")]
    pub limits: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum InboundArg {
    Accept,
    Auto,
    Hold,
    Refuse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum CeilingArg {
    Ask,
    Auto,
    Yolo,
}

#[derive(Subcommand)]
pub enum CommissionAction {
    /// List commissions, newest request first
    List {
        /// Only commissions in this state
        #[arg(long, value_name = "STATE", value_enum)]
        state: Option<CommissionStateArg>,
        /// Only requests that wait for your approval
        #[arg(long)]
        awaiting_approval: bool,
        /// Only commissions this agent requested or is assigned, by id or messaging name, such as Acme/builder in the space Acme
        #[arg(long, value_name = "AGENT", value_parser = address_in_space(parse_agent_name))]
        agent: Option<String>,
        /// How many commissions to print
        #[arg(
            short = 'n',
            long,
            value_name = "COUNT",
            default_value_t = DEFAULT_COMMISSION_LIMIT,
            value_parser = value_parser!(u32).range(1..=MAX_COMMISSION_LIMIT)
        )]
        limit: u32,
        /// One JSON object per commission
        #[arg(long)]
        json: bool,
    },
    /// Show one commission and the text of its request
    Show(CommissionTarget),
    /// Approve a request that waits for your approval, which mails it to its assignee; the assignee still accepts it
    Approve(CommissionTarget),
    /// Reject a request that waits for your approval, which declines it and tells its requester why
    Reject {
        #[command(flatten)]
        target: CommissionTarget,
        /// Why, which the requester reads
        #[arg(long, value_name = "TEXT")]
        reason: String,
    },
    /// Send the assignee of an accepted or running commission your guidance, which it reads at its next step and which may wake it
    Guide {
        #[command(flatten)]
        target: CommissionTarget,
        /// The guidance, at most 4 KiB
        #[arg(value_name = "TEXT")]
        text: String,
        /// Also stop the step the assignee works on, while the commission is in progress
        #[arg(long)]
        interrupt: bool,
    },
    /// Cancel an unfinished commission, which stops the assignee's work on it and tells its requester why
    Cancel {
        #[command(flatten)]
        target: CommissionTarget,
        /// Why, which the requester reads
        #[arg(long, value_name = "TEXT")]
        reason: String,
    },
}

#[derive(Args)]
pub struct CommissionTarget {
    /// The commission's id
    #[arg(value_name = "COMMISSION_ID", value_parser = parse_commission_id)]
    pub commission: CommissionId,
    /// The revision you decide on; the current one by default
    #[arg(long, value_name = "N")]
    pub revision: Option<u32>,
    /// Print the commission as JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum CommissionStateArg {
    Requested,
    Accepted,
    InProgress,
    Completed,
    Failed,
    Declined,
    Cancelled,
}

fn parse_commission_id(value: &str) -> Result<CommissionId, String> {
    value.parse().map_err(|_| INVALID_COMMISSION_ID.to_owned())
}

fn parse_request_key(value: &str) -> Result<String, &'static str> {
    check_request_key(value).map(|()| value.to_owned())
}

fn parse_bare_handle(value: &str) -> Result<String, String> {
    parse_handle(value.strip_prefix('@').unwrap_or(value))
}

fn parse_agent_id(value: &str) -> Result<AgentId, String> {
    value.parse().map_err(|_| INVALID_AGENT_ID.to_owned())
}

/// An agent id, or a messaging name with or without its @.
fn parse_agent_name(value: &str) -> Result<String, String> {
    match value.parse::<AgentId>() {
        Ok(id) => Ok(id.to_string()),
        Err(_) => parse_bare_handle(value),
    }
}

/// Takes what `parse` does, alone or after its space, as in
/// `Acme/ci.failures`.
fn in_space(
    parse: fn(&str) -> Result<String, String>,
) -> impl Fn(&str) -> Result<String, String> + Clone + Send + Sync {
    move |value: &str| match value.rsplit_once(PATH_SEPARATOR) {
        Some((space, name)) => Ok(format!("{space}{PATH_SEPARATOR}{}", parse(name)?)),
        None => parse(value),
    }
}

/// [`in_space`] for a messaging name, whose `@` stands before the space.
fn address_in_space(
    parse: fn(&str) -> Result<String, String>,
) -> impl Fn(&str) -> Result<String, String> + Clone + Send + Sync {
    let parse = in_space(parse);
    move |value: &str| parse(value.strip_prefix('@').unwrap_or(value))
}

#[derive(Subcommand)]
pub enum TokenAction {
    /// List the hub's ingress tokens, without their secrets
    List {
        /// One JSON object per token
        #[arg(long)]
        json: bool,
    },
    /// Create an ingress token and print its secret, which is shown only this once
    Create {
        /// The sender name recipients see for the token's messages
        #[arg(long, value_name = "LABEL", value_parser = parse_label, allow_hyphen_values = true)]
        label: String,
        /// The space the token reaches, by name, path, or id; General by default. --to and --topic name what is in it
        #[arg(long, value_name = "SPACE")]
        space: Option<String>,
        #[command(flatten)]
        scopes: TokenScopeArgs,
        #[command(flatten)]
        limits: TokenLimitArgs,
        /// Also require an HMAC signature on each request, made with a signing key printed once
        #[arg(long)]
        signed: bool,
        /// Make a token that only streams the hub's mail events and can never send
        #[arg(long, conflicts_with_all = ["to", "topics", "signed"])]
        subscribe: bool,
        /// Print the token, its secret, and any signing key as JSON
        #[arg(long)]
        json: bool,
    },
    /// Change an ingress token's label, scopes, policy, or limits
    #[command(group(
        ArgGroup::new("token_changes")
            .required(true)
            .multiple(true)
            .args(["label", "to", "topics", "policy", "rate", "daily_messages", "daily_bytes", "daily_usd"])
    ))]
    Change {
        #[command(flatten)]
        token: TokenId,
        /// The sender name recipients see for the token's messages
        #[arg(long, value_name = "LABEL", value_parser = parse_label, allow_hyphen_values = true)]
        label: Option<String>,
        #[command(flatten)]
        scopes: TokenScopeArgs,
        #[command(flatten)]
        limits: TokenLimitArgs,
        /// Print the token as JSON
        #[arg(long)]
        json: bool,
    },
    /// Revoke an ingress token, so the hub refuses its requests from then on
    Revoke(TokenId),
}

#[derive(Args)]
pub struct TokenId {
    /// The token's id, as `tokens list` prints it
    #[arg(value_name = "ID", value_parser = parse_token_id)]
    pub id: MailTokenId,
}

#[derive(Args)]
pub struct TokenScopeArgs {
    /// A messaging name the token may send to, with or without its @; repeat for more
    #[arg(long, value_name = "NAME", value_parser = parse_handle_address)]
    pub to: Vec<String>,
    /// A topic pattern the token may publish to, such as ci.*; repeat for more
    #[arg(long = "topic", value_name = "PATTERN", value_parser = parse_pattern)]
    pub topics: Vec<String>,
}

#[derive(Args)]
pub struct TokenLimitArgs {
    /// Whether the token's messages wait for review (hold, the default) or follow each recipient's inbound policy (accept)
    #[arg(long, value_name = "POLICY", value_enum)]
    pub policy: Option<TokenPolicyArg>,
    /// Requests the token may make a minute
    #[arg(long, value_name = "N", value_parser = value_parser!(u32).range(1..))]
    pub rate: Option<u32>,
    /// Messages the token may send a day
    #[arg(long, value_name = "N", value_parser = value_parser!(u32).range(1..))]
    pub daily_messages: Option<u32>,
    /// Message bytes the token may send a day
    #[arg(long, value_name = "BYTES", value_parser = value_parser!(u64).range(1..=i64::MAX as u64))]
    pub daily_bytes: Option<u64>,
    /// US dollars, at list price, that the agent turns this token's messages start may spend a day
    #[arg(long, value_name = "USD")]
    pub daily_usd: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum TokenPolicyArg {
    Hold,
    Accept,
}

impl From<TokenPolicyArg> for TokenPolicy {
    fn from(policy: TokenPolicyArg) -> Self {
        match policy {
            TokenPolicyArg::Hold => Self::Hold,
            TokenPolicyArg::Accept => Self::Accept,
        }
    }
}

fn parse_token_id(id: &str) -> Result<MailTokenId, String> {
    id.parse().map_err(|_| INVALID_TOKEN_ID.to_owned())
}

fn parse_subscription_id(id: &str) -> Result<SubscriptionId, String> {
    id.parse().map_err(|_| INVALID_SUBSCRIPTION_ID.to_owned())
}

fn event_kind_parser() -> impl TypedValueParser<Value = EventKind> {
    PossibleValuesParser::new(EVENT_KINDS.map(EventKind::as_str))
        .try_map(|kind| kind.parse::<EventKind>())
}

#[derive(Subcommand)]
pub enum SubscriptionAction {
    /// List a subscribe token's subscriptions and how far each was acknowledged
    List {
        #[command(flatten)]
        token: TokenId,
        /// One JSON object per subscription
        #[arg(long)]
        json: bool,
    },
    /// Open a subscription for a subscribe token, which streams the events after the newest one; a token holds at most 4
    Create {
        #[command(flatten)]
        token: TokenId,
        /// Only events of this kind; repeat for more
        #[arg(long = "kind", value_name = "KIND", value_parser = event_kind_parser())]
        kinds: Vec<EventKind>,
        /// Only events on topics this pattern matches, such as ci.*; repeat for more
        #[arg(long = "topic", value_name = "PATTERN", value_parser = parse_pattern)]
        topics: Vec<String>,
        /// Only events about this agent, by id or messaging name, or on a --topic; repeat for more
        #[arg(long = "agent", value_name = "AGENT", value_parser = parse_agent_name)]
        agents: Vec<String>,
        /// Print the subscription as JSON
        #[arg(long)]
        json: bool,
    },
    /// Remove a subscription, which ends its stream and forgets its acknowledgement
    Remove {
        #[command(flatten)]
        token: TokenId,
        /// The subscription's id, as `subscriptions list` prints it
        #[arg(value_name = "SUBSCRIPTION", value_parser = parse_subscription_id)]
        subscription: SubscriptionId,
    },
}

#[derive(Subcommand)]
pub enum GroupAction {
    /// Create a consumer group; topic publications from then on queue its work
    Create {
        #[command(flatten)]
        group: GroupName,
        /// A topic pattern whose publications become work, such as ci.*; repeat for more
        #[arg(long = "topic", value_name = "PATTERN", value_parser = parse_pattern, required = true)]
        topics: Vec<String>,
        #[command(flatten)]
        policy: GroupPolicyArgs,
        /// Print the group as JSON
        #[arg(long)]
        json: bool,
    },
    /// List every consumer group with its policy and work counts
    List {
        /// One JSON object per group
        #[arg(long)]
        json: bool,
    },
    /// Show a consumer group with its policy and work counts
    Show {
        #[command(flatten)]
        group: GroupName,
        /// Print the group as JSON
        #[arg(long)]
        json: bool,
    },
    /// Change a consumer group's topic patterns or policy
    #[command(group(
        ArgGroup::new("changes")
            .required(true)
            .multiple(true)
            .args(["topics", "concurrency", "attempts", "backlog"])
    ))]
    Update {
        #[command(flatten)]
        group: GroupName,
        /// Replace the topic patterns with these; repeat for more
        #[arg(long = "topic", value_name = "PATTERN", value_parser = parse_pattern)]
        topics: Vec<String>,
        #[command(flatten)]
        policy: GroupPolicyArgs,
        /// Print the group as JSON
        #[arg(long)]
        json: bool,
    },
    /// Stop handing a group's work to members; publications still queue it
    Pause(GroupName),
    /// Hand a paused group's work to members again
    Resume(GroupName),
    /// Delete a consumer group whose work has all finished, together with that work
    Delete(GroupName),
}

#[derive(Args)]
pub struct GroupName {
    /// The consumer group's name, such as build-fixes, or Acme/build-fixes in the space Acme
    #[arg(value_name = "NAME", value_parser = in_space(parse_group))]
    pub name: String,
}

#[derive(Args)]
pub struct GroupPolicyArgs {
    /// Work items the group's members hold at once
    #[arg(long, value_name = "N", value_parser = value_parser!(u32).range(1..=i64::from(MAX_CONCURRENCY)))]
    pub concurrency: Option<u32>,
    /// Claims a work item gets before it fails
    #[arg(long, value_name = "N", value_parser = value_parser!(u32).range(1..=i64::from(MAX_ATTEMPTS)))]
    pub attempts: Option<u32>,
    /// Unfinished work items the group holds before publishing to its topics is refused
    #[arg(long, value_name = "N", value_parser = value_parser!(u32).range(1..=i64::from(MAX_BACKLOG)))]
    pub backlog: Option<u32>,
}

#[derive(Subcommand)]
pub enum WorkAction {
    /// List work items, newest first
    List {
        /// Only this consumer group's work
        #[arg(long, value_name = "NAME", value_parser = in_space(parse_group))]
        group: Option<String>,
        /// Only work in this state; repeat for more
        #[arg(long = "state", value_name = "STATE", value_enum)]
        states: Vec<WorkStateArg>,
        /// How many of the newest matching items to print
        #[arg(
            short = 'n',
            long,
            value_name = "COUNT",
            default_value_t = DEFAULT_MESSAGE_LIMIT,
            value_parser = value_parser!(u32).range(1..=MAX_MESSAGE_LIMIT)
        )]
        limit: u32,
        /// Only items queued before this one, to page back from the last item printed
        #[arg(long, value_name = "WORK")]
        before: Option<String>,
        /// One JSON object per item, without session ids
        #[arg(long)]
        json: bool,
    },
    /// Show a work item with its attempts and the message it carries
    Show(WorkTarget),
    /// Queue a paused, failed, or cancelled item again with fresh attempts
    Retry(WorkTarget),
    /// Hold a pending item back until it is retried
    Pause(WorkTarget),
    /// Cancel a pending, paused, or failed item
    Cancel(WorkTarget),
}

#[derive(Args)]
pub struct WorkTarget {
    /// The work item's name
    #[arg(value_name = "WORK")]
    pub work: String,
    /// Print the item as JSON, without session ids
    #[arg(long)]
    pub json: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum WorkStateArg {
    Pending,
    Leased,
    Pausing,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

impl From<WorkStateArg> for WorkState {
    fn from(state: WorkStateArg) -> Self {
        match state {
            WorkStateArg::Pending => Self::Pending,
            WorkStateArg::Leased => Self::Leased,
            WorkStateArg::Pausing => Self::Pausing,
            WorkStateArg::Paused => Self::Paused,
            WorkStateArg::Completed => Self::Completed,
            WorkStateArg::Failed => Self::Failed,
            WorkStateArg::Cancelled => Self::Cancelled,
        }
    }
}

#[derive(Args)]
pub struct MessageArgs {
    /// The sender name recipients see; one name shares one rate limit
    #[arg(long, value_name = "LABEL", default_value = DEFAULT_LABEL, value_parser = parse_label)]
    pub from: String,
    /// Print the receipt as JSON
    #[arg(long)]
    pub json: bool,
    /// A retry key: repeating it with the same message returns the first
    /// receipt instead of sending again, for a day
    #[arg(long, value_name = "KEY", value_parser = parse_request_key)]
    pub key: Option<String>,
    /// The message needs nothing from its readers: it goes to their message
    /// history and starts no turn
    #[arg(long)]
    pub quiet: bool,
    /// The message text; read from stdin when omitted
    #[arg(value_name = "TEXT")]
    pub text: Option<String>,
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum MobileAction {
    /// Configure the server and print a one-time pairing link
    Setup {
        /// Accept each setup change without prompting
        #[arg(long)]
        yes: bool,
        /// Listen on this IP on a trusted network instead of using Connect
        #[arg(long, value_name = "IP", value_parser = parse_bind)]
        lan: Option<IpAddr>,
    },
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum ServeAction {
    /// Start the server at login under your OS user
    Install {
        /// Accept restarting the server without prompting
        #[arg(long)]
        yes: bool,
        /// Address for the login service to listen on
        #[arg(long, value_name = "IP", value_parser = parse_bind)]
        bind: Option<IpAddr>,
        /// Port for the login service to listen on
        #[arg(long)]
        port: Option<u16>,
    },
    /// Stop the login service and remove it
    Uninstall,
    /// Restart the running server in place, on the binary it started from,
    /// such as a newer build at the same path
    Restart {
        #[arg(
            long,
            help = "If the database needs an upgrade, save and stop idle session hosts and reopen them after the upgrade"
        )]
        migrate: bool,
    },
    /// Print a one-time link that signs another device in to the running server
    Pair {
        /// Print a one-time `caudra link` command that pairs another Caudra
        /// process with the running server instead
        #[arg(long, conflicts_with = "interface")]
        node: bool,
        /// Show the link of the interface with this name or address, such as
        /// tailscale0 or 100.64.0.2, without asking
        #[arg(long, value_name = "NAME|IP")]
        interface: Option<String>,
    },
    /// List the Caudra processes paired with the running server, change what it grants one, or
    /// revoke one
    Nodes {
        #[command(subcommand)]
        action: NodesAction,
    },
    /// List the firewall profiles this hub gives the machines it manages, change them, and choose
    /// which machines get each
    Firewall {
        #[command(subcommand)]
        action: HubFirewallAction,
    },
    /// List, start, stop, or restart the processes that run new local chats
    /// when [serve] session_holders is on
    Sessions {
        #[command(subcommand)]
        action: SessionsAction,
    },
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum SessionsAction {
    /// List each session host with its state and build. Works without a
    /// running server
    List,
    /// Start a stopped session's host. Needs a running server
    Start {
        /// The session's id
        id: SessionId,
    },
    #[command(
        about = "Save and stop an idle session's host, even without a running server. Reopening the chat starts the host again"
    )]
    Stop {
        /// The session's id
        #[arg(required_unless_present = "idle", conflicts_with = "idle")]
        id: Option<SessionId>,
        /// Stop every idle host and list the busy ones it skipped
        #[arg(long)]
        idle: bool,
        /// Stop the host even while it works, which cancels its work
        #[arg(long, conflicts_with = "idle")]
        force: bool,
    },
    /// Save an idle session's host and start it again on the current build.
    /// Needs a running server
    Restart {
        /// The session's id
        #[arg(required_unless_present = "idle", conflicts_with = "idle")]
        id: Option<SessionId>,
        /// Restart every idle host and list the busy ones it skipped
        #[arg(long)]
        idle: bool,
        /// Restart the host even while it works, which cancels its work
        #[arg(long, conflicts_with = "idle")]
        force: bool,
    },
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum NodeAction {
    /// Inside a computer that runs Caudra, ask its agent to work there. Your
    /// hub picks the model and pays for it, within the limits you set
    Ask {
        /// What the agent should do
        prompt: String,
        /// A folder in the computer's workspace, the current one by default
        #[arg(long, value_name = "DIR", conflicts_with = "session")]
        directory: Option<PathBuf>,
        /// Continue this session of the computer
        #[arg(long, value_name = "ID")]
        session: Option<SessionId>,
        /// One of the models the computer may use, such as
        /// anthropic/claude-opus-5-6
        #[arg(long, value_name = "MODEL")]
        model: Option<String>,
        /// Let the agent change files and run commands. Your hub asks you to
        /// allow each call
        #[arg(long)]
        allow_changes: bool,
    },
    /// Start the node at login under your OS user, in the current directory
    Install {
        /// Accept restarting the node without prompting
        #[arg(long)]
        yes: bool,
        /// A directory hubs may start sessions in, as caudra node --root
        /// takes it. Repeat for more
        #[arg(long = "root", value_name = "DIR")]
        roots: Vec<PathBuf>,
        /// A paired hub to link to, as caudra node --hub takes it. Repeat
        /// for more
        #[arg(long = "hub", value_name = "HUB")]
        hubs: Vec<String>,
        /// What a hub lists this machine as when it links for the first
        /// time, as caudra node --name takes it
        #[arg(long, value_name = "NAME")]
        name: Option<NodeLabel>,
    },
    /// Stop the login service and remove it
    Uninstall,
    /// Restart the running node in place, on the binary it started from,
    /// such as a newer build at the same path
    Restart,
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum LinkAction {
    /// List the id, label, and address of each hub this machine paired with
    List,
    /// Show whether this machine still links to a hub, or to each one
    Status {
        /// The hub's id or label, as caudra link list prints it
        hub: Option<String>,
    },
    /// Forget a hub: caudra node closes its link and never dials it again,
    /// and a new invitation pairs it again
    Remove {
        /// The hub's id or label, as caudra link list prints it
        hub: String,
    },
    /// Make a new link key for this machine and forget every hub it paired
    /// with, which then needs a new invitation. Stop caudra serve, caudra
    /// node, and TUIs that link first
    ResetKey {
        /// Confirm without prompting
        #[arg(long)]
        yes: bool,
    },
    /// Print this machine's node id, the one hubs list it under. Makes no
    /// link key when it has none
    Whoami {
        /// Print {"node_id": "..."}
        #[arg(long)]
        json: bool,
    },
    /// Hand management of this machine to a paired hub, or stop every hub
    /// managing it. The managing hub can list this machine's provider
    /// accounts, check their quota, and change which one it uses. The
    /// others still reach its sessions, files, and terminals
    Manage {
        /// The hub's id or label, as caudra link list prints it
        #[arg(required_unless_present = "none")]
        hub: Option<String>,
        /// Stop the hub that manages this machine from managing it
        #[arg(long, conflicts_with = "hub")]
        none: bool,
    },
    /// Show the link limits in force here and whose they are, or change this
    /// machine's own. While a hub manages this machine, it sets them
    Limits {
        /// A directory hubs may start sessions in and reach files,
        /// terminals, and browser file URLs under. Repeat for more
        #[arg(long = "root", value_name = "DIR")]
        roots: Vec<PathBuf>,
        /// Whether hubs may start sessions here
        #[arg(long, value_name = "BOOL")]
        allow_new_sessions: Option<bool>,
        /// The highest permission mode a hub's sessions run in: ask, auto,
        /// or yolo
        #[arg(long, value_name = "MODE", value_parser = parse_permission_mode)]
        max_permission_mode: Option<PermissionMode>,
        /// A service hubs reach: workbench, terminal, browser, mail, or
        /// memory. Repeat for more
        #[arg(long = "service", value_name = "SERVICE", value_parser = parse_link_service)]
        services: Vec<LinkService>,
        /// Let hubs reach none of the services
        #[arg(long, conflicts_with = "services")]
        no_services: bool,
        /// Clear every limit before setting the ones named, so the others
        /// take their defaults
        #[arg(long)]
        reset: bool,
    },
}

fn parse_permission_mode(value: &str) -> Result<PermissionMode, String> {
    serde_json::from_value(Value::String(value.to_owned()))
        .map_err(|_| format!("{value} is not a permission mode: ask, auto, or yolo"))
}

fn parse_link_service(value: &str) -> Result<LinkService, String> {
    LinkService::named(value).ok_or_else(|| {
        format!("{value} is not a service: workbench, terminal, browser, mail, or memory")
    })
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum ConnectAction {
    /// Show whether the running server is online through the relay, its
    /// address, and its certificate
    Status,
    /// Close the tunnel. The device keeps its name and certificate for
    /// caudra connect to turn it on again
    Disable,
    /// Revoke this device at the relay and delete its keys and certificates
    Forget,
    /// Give this device a new secret address. The current one stops working
    /// once the relay accepts the new one
    Rotate {
        /// Confirm the address change without prompting
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand)]
pub enum ProjectAction {
    /// Resolve the folder and show its project or suggested matches
    Show,
    /// List projects, their local folders, and folders still waiting for a match
    List,
    /// Confirm the folder belongs to a project, by id or unique name
    Bind {
        project: String,
        /// Write .caudra/project.toml in the checkout so other clones can identify the project
        #[arg(long)]
        marker: bool,
        /// Replace a conflicting project marker
        #[arg(long, requires = "marker")]
        force: bool,
    },
    /// Refuse all project matches for this folder until an explicit bind
    Unbind,
    /// Edit the bound project's name, description, or both
    Rename {
        #[arg(required_unless_present = "description")]
        name: Option<String>,
        #[arg(long)]
        description: Option<String>,
    },
    /// Merge one project into another, keeping the old id as an alias
    Merge {
        from: String,
        into: String,
        /// Confirm the merge without prompting
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand, Debug, PartialEq)]
pub enum SpaceAction {
    /// List the spaces, each below the one it is in
    List,
    /// Show a space: every limit on it and where the limit comes from, what the space holds, and what it spent
    Show {
        /// The space's name, its path such as Acme/Release, or its id
        space: String,
    },
    /// Create a space. Its agents start in YOLO unless --mode says otherwise
    New {
        name: String,
        /// Put it inside this space, so the limits there hold in it too
        #[arg(long = "in", value_name = "SPACE")]
        parent: Option<String>,
        #[command(flatten)]
        edit: SpaceEdit,
    },
    /// Rename a space, put it inside another one, or change its limits
    Set {
        space: String,
        #[arg(long)]
        name: Option<String>,
        /// Put it inside this space. "All spaces" takes it back out
        #[arg(long = "in", value_name = "SPACE")]
        parent: Option<String>,
        #[command(flatten)]
        edit: SpaceEdit,
    },
    /// Move a project, or something else a space holds, to another space. A project takes along its sessions and the memory collections that show only in it
    Move {
        #[command(flatten)]
        item: SpaceItemArgs,
        space: String,
    },
    /// Allow something a space blocks, such as a tool or a website
    Allow {
        /// The space that blocks it
        space: String,
        /// The part of its limits that blocks it, or read_only_commands to let a blocked shell run only commands that read
        #[arg(value_parser = limit_part_parser())]
        part: String,
        /// What to allow. Under blocked it is the whole entry in one argument, such as "shell git push *". Leave it out with read_only_commands
        item: Option<String>,
    },
    /// Block something in a space, such as a tool or a website
    Block {
        space: String,
        /// The part of its limits to change
        #[arg(value_parser = blocked_part_parser())]
        part: LimitPart,
        /// What to block, such as shell or example.com
        item: String,
    },
    /// Let another space use something without moving it there
    Share {
        #[command(flatten)]
        item: SpaceItemArgs,
        space: String,
        /// Let it read only, which is the default for memory
        #[arg(long)]
        read: bool,
        /// Let it change the notes of a memory collection as well
        #[arg(long = "use", conflicts_with_all = ["read", "stop"])]
        write: bool,
        /// Stop sharing it with that space
        #[arg(long, conflicts_with = "read")]
        stop: bool,
    },
    /// Stop what runs in a space and in the spaces inside it, until you resume it
    Pause { space: String },
    /// Let agents work in a paused space again
    Resume { space: String },
    /// Delete a space and move what it holds to another one
    Delete {
        space: String,
        /// The space that takes its projects, sessions, and inner spaces
        #[arg(long, value_name = "SPACE")]
        into: String,
        /// Confirm the deletion without prompting
        #[arg(long)]
        yes: bool,
    },
    /// List the changes to one space, or to all of them, newest first
    History { space: Option<String> },
    /// Print every space with its mode and limits as TOML
    Export,
    /// Create and update spaces from a file `caudra space export` printed. Spaces it leaves out stay as they are
    Import {
        /// The file, or - for standard input
        file: PathBuf,
    },
}

#[derive(Args, Debug, PartialEq)]
pub struct SpaceItemArgs {
    /// What to move or share: project, memory, computer, browser_profile, agent, topic, app, or secret
    #[arg(value_name = "KIND")]
    pub kind: ItemKind,
    /// Its name or id. A secret saved in a space other than General is SPACE/NAME, such as Acme/Release/GH_TOKEN
    #[arg(value_name = "ITEM")]
    pub item: String,
}

#[derive(Args, Debug, PartialEq)]
pub struct SpaceEdit {
    /// The mode new sessions start in: ask, auto, or yolo; none for the mode this machine uses
    #[arg(long, value_name = "MODE", value_parser = parse_space_mode)]
    pub mode: Option<OrNone<PermissionMode>>,
    /// Replace the limits with the ones in this TOML file, or in standard input for -; none for no limits. An empty file is refused
    #[arg(long, value_name = "FILE", value_parser = parse_limits_file)]
    pub limits: Option<OrNone<PathBuf>>,
    /// The most its agents may spend, such as 20/day in dollars at list price or "5000000 tokens/week"; none for no budget
    #[arg(long, value_name = "BUDGET", value_parser = parse_budget)]
    pub budget: Option<OrNone<Budget>>,
}

/// A value the word `none` clears.
#[derive(Clone, Debug, PartialEq)]
pub struct OrNone<T>(pub Option<T>);

impl<T> OrNone<T> {
    fn parse(value: &str, parse: impl FnOnce(&str) -> Result<T, String>) -> Result<Self, String> {
        let set = (value != NONE).then(|| parse(value)).transpose()?;
        Ok(Self(set))
    }
}

/// The names of the parts `caudra space allow` can change.
fn limit_part_parser() -> PossibleValuesParser {
    let parts = LimitPart::ALL.map(LimitPart::path).into_iter();
    PossibleValuesParser::new(parts.chain([BLOCKED, READ_ONLY_COMMANDS]))
}

fn blocked_part_parser() -> impl TypedValueParser<Value = LimitPart> {
    PossibleValuesParser::new(LimitPart::ALL.map(LimitPart::path))
        .try_map(|part| LimitPart::from_path(&part).ok_or(NO_LIMIT_PART))
}

fn parse_space_mode(value: &str) -> Result<OrNone<PermissionMode>, String> {
    OrNone::parse(value, parse_permission_mode)
}

fn parse_limits_file(value: &str) -> Result<OrNone<PathBuf>, String> {
    OrNone::parse(value, |file| Ok(file.into()))
}

fn parse_budget(value: &str) -> Result<OrNone<Budget>, String> {
    OrNone::parse(value, |value| {
        budget(value).ok_or_else(|| INVALID_BUDGET.to_owned())
    })
}

fn budget(value: &str) -> Option<Budget> {
    let (amount, per) = value.split_once('/')?;
    let per: BudgetPeriod = serde_json::from_value(Value::String(per.trim().to_owned())).ok()?;
    let amount = amount.trim();
    Some(match amount.strip_suffix(TOKENS_SUFFIX) {
        Some(tokens) => Budget {
            usd: None,
            tokens: Some(tokens.trim().parse().ok()?),
            per,
        },
        None => Budget {
            usd: Some(amount.trim_start_matches('$').parse().ok()?),
            tokens: None,
            per,
        },
    })
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum MemoryAction {
    /// List the collections this machine shares with nodes, with each
    /// node, the collections it mirrors from hubs, with each hub, and the
    /// collections its hub refused to create, with the reason
    Collections,
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum NodesAction {
    /// List every paired node and each process of this machine linked now
    List,
    /// Grant a node exactly the scopes named, among sessions, workbench, terminal, browser,
    /// mail, mail:wake, memory, and mail:control
    Grant {
        /// The node's id, as caudra serve nodes list prints it
        id: String,
        #[arg(required_unless_present = "none", value_name = "SCOPE")]
        scopes: Vec<String>,
        /// Take every scope away. The node stays paired
        #[arg(long, conflicts_with = "scopes")]
        none: bool,
    },
    /// Close every link of a node and take back what the server lent it. A
    /// new invitation pairs it again
    Remove {
        /// The node's id, as caudra serve nodes list prints it
        id: String,
    },
    /// Close every link of a node and refuse it from then on, even with a new
    /// invitation, as for a lost or compromised machine
    Revoke {
        /// The node's id, as caudra serve nodes list prints it
        id: String,
    },
}

#[derive(Subcommand, Debug, PartialEq, Eq)]
pub enum HubFirewallAction {
    /// List each hub profile with the machines that hold it and whether each applied it
    List {
        /// Print the hub's listing as JSON
        #[arg(long)]
        json: bool,
    },
    /// Show a hub profile's presets, rules, and the computers each machine applied it to,
    /// marking those that need a review
    Show {
        /// The profile's name or id, as caudra serve firewall list prints them
        #[arg(value_name = "PROFILE")]
        id: String,
        /// Print the profile and its machines as JSON
        #[arg(long)]
        json: bool,
    },
    /// Add a hub profile. Give it to machines with assign
    Create {
        name: String,
        #[command(flatten)]
        rules: HubFirewallRules,
        /// Give it to this hub and every machine it manages, including ones it manages later
        #[arg(long)]
        all: bool,
    },
    /// Rename a hub profile or replace its rules. Every machine that holds it applies the change.
    /// Rules that let computers reach more list those computers first and ask to confirm
    Edit {
        /// The profile's name or id, as caudra serve firewall list prints them
        #[arg(value_name = "PROFILE")]
        id: String,
        #[arg(long)]
        name: Option<String>,
        #[command(flatten)]
        rules: HubFirewallRules,
        /// Save without asking after listing the computers whose access widens. Required
        /// outside a terminal
        #[arg(long)]
        confirm: bool,
    },
    /// Let the computers a machine held back a hub profile's rules for take them, after listing
    /// them. Machines hold back rules that let computers nobody reviewed reach more
    Review {
        /// The profile's name or id, as caudra serve firewall list prints them
        #[arg(value_name = "PROFILE")]
        id: String,
        /// Save without asking after listing the computers. Required outside a terminal
        #[arg(long)]
        confirm: bool,
    },
    /// Give a hub profile to machines: labels or node IDs from caudra serve nodes list, or self
    /// for this hub
    Assign {
        /// The profile's name or id, as caudra serve firewall list prints them
        #[arg(value_name = "PROFILE")]
        id: String,
        /// Machines to give it to: labels or node IDs, or self for this hub
        #[arg(
            value_name = "NODE",
            required_unless_present = "all",
            conflicts_with = "all"
        )]
        nodes: Vec<String>,
        /// Give it to this hub and every machine it manages, including ones it manages later
        #[arg(long)]
        all: bool,
    },
    /// Take a hub profile off machines, named as for assign. Their copies keep its rules as
    /// detached profiles
    Withdraw {
        /// The profile's name or id, as caudra serve firewall list prints them
        #[arg(value_name = "PROFILE")]
        id: String,
        /// Machines to take it off: labels or node IDs, or self for this hub
        #[arg(
            value_name = "NODE",
            required_unless_present = "all",
            conflicts_with = "all"
        )]
        nodes: Vec<String>,
        /// Stop giving it to every machine, so only the machines named before keep it
        #[arg(long)]
        all: bool,
    },
    /// Delete a hub profile. Machines that held it keep its rules as detached profiles
    Remove {
        /// The profile's name or id, as caudra serve firewall list prints them
        #[arg(value_name = "PROFILE")]
        id: String,
    },
    /// Move a machine's own profile to the hub, which gives it back to that machine. Its
    /// computers keep the same access
    Import {
        /// The machine's label or node ID, or self for this hub, then the profile's name
        #[arg(value_name = "NODE:NAME", value_parser = parse_machine_profile)]
        profile: MachineProfile,
        /// Name it NEW on the hub, as when the hub keeps a profile of the same name
        #[arg(long, value_name = "NEW")]
        name: Option<String>,
    },
}

/// The rules of a hub profile, from the command line or a file.
#[derive(Args, Debug, PartialEq, Eq)]
pub struct HubFirewallRules {
    #[arg(
        long,
        conflicts_with = "policy_file",
        help = "Use offline, internet, a JSON policy or versioned presets such as github@1+development@1"
    )]
    pub policy: Option<String>,
    /// Read a JSON policy from this file
    #[arg(long, value_name = "PATH")]
    pub policy_file: Option<PathBuf>,
}

/// One of a machine's own firewall profiles, by name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineProfile {
    pub node: String,
    pub name: String,
}

fn parse_machine_profile(input: &str) -> Result<MachineProfile, String> {
    match input.split_once(':') {
        Some((node, name)) if !node.is_empty() && !name.is_empty() => Ok(MachineProfile {
            node: node.to_owned(),
            name: name.to_owned(),
        }),
        _ => Err(MACHINE_PROFILE_FORMAT.to_owned()),
    }
}

#[derive(Subcommand)]
pub enum ConfigAction {
    /// List every file Caudra reads settings from, and which ones exist
    Files,
    /// Print every setting a file takes, commented out and set to its default
    Example {
        /// The file, by stem or by name, such as mcp or mcp.toml
        #[arg(
            value_name = "FILE",
            value_parser = example_file_parser(),
            default_value = files::CAUDRA.stem()
        )]
        file: &'static ConfigFile,
    },
    /// Upgrade the global config files to this Caudra's format, backing each up first
    Migrate {
        /// Also upgrade the project files in .caudra/, which teammates then need this Caudra to read
        #[arg(long)]
        project: bool,
        /// Print what would change, with a diff per file, and write nothing
        #[arg(long)]
        dry_run: bool,
    },
}

/// The stems are the listed values, and the file names are aliases.
fn example_file_parser() -> impl TypedValueParser<Value = &'static ConfigFile> {
    PossibleValuesParser::new(
        files::examples().map(|file| PossibleValue::new(file.stem()).alias(file.name)),
    )
    .try_map(|name| files::find_example(&name).ok_or(NO_REFERENCE))
}

#[derive(Subcommand)]
pub enum DecisionAction {
    #[command(about = "Show decision-engine configuration without contacting the endpoint")]
    Status,
    #[command(about = "List configured decision endpoints and which one is active")]
    List,
    #[command(
        about = "Make a configured decision endpoint active for new sessions, or turn decisions off"
    )]
    Use {
        #[arg(value_name = "NAME|off")]
        name: String,
    },
    #[command(about = "Ask a decision endpoint one fixed question to check its URL, key and model")]
    Test {
        /// The endpoint to test; the active one when left out
        name: Option<String>,
    },
    #[command(about = "Rename a decision endpoint, with its saved key and the choice of it")]
    Rename { from: String, to: String },
    #[command(about = "Show logged decision counts, latency and labelled agreement as JSON")]
    Stats {
        #[arg(long)]
        feature: Option<String>,
    },
    #[command(about = "Export labelled decisions as laya-evals JSONL to stdout")]
    Export {
        #[arg(long)]
        feature: Option<String>,
    },
    #[command(about = "Delete all locally logged decisions")]
    Purge {
        #[arg(long, required = true)]
        yes: bool,
    },
}

#[derive(Subcommand)]
pub enum EmbeddingAction {
    #[command(about = "List configured embedding endpoints and which one is active")]
    List,
    #[command(about = "Make a configured embedding endpoint active, or turn embeddings off")]
    Use {
        #[arg(value_name = "NAME|off")]
        name: String,
    },
    #[command(about = "Embed one word to check an endpoint's URL, key and model")]
    Test {
        /// The endpoint to test; the active one when left out
        name: Option<String>,
    },
    #[command(about = "Rename an embedding endpoint, with its saved key and the choice of it")]
    Rename { from: String, to: String },
}

#[derive(Subcommand)]
pub enum PermissionAction {
    #[command(
        about = "Propose command patterns from bounded history under declared standard-Bash assumptions; never installs rules"
    )]
    Discover {
        #[arg(
            long,
            value_name = "ABSOLUTE_PATH",
            help = "Match the stored current project cwd exactly (approximate historical context); defaults to the current directory, without resolving historical paths"
        )]
        project: Option<PathBuf>,
        #[arg(
            long,
            value_name = "COUNT",
            help = "Maximum proposals; default 10, clamped to 1–64"
        )]
        limit: Option<usize>,
        #[arg(
            long,
            value_name = "RFC3339",
            help = "Include history UUIDv7 creation times at or after this cutoff; not proof of execution time"
        )]
        since: Option<String>,
        #[arg(
            long,
            help = "Emit safe observed literal values, pattern definitions and evidence as JSON; omitted inputs are never printed"
        )]
        json: bool,
    },
    #[command(
        about = "Summarize a bounded read-only sample of permission log events without exposing log values"
    )]
    Audit {
        #[arg(
            long,
            value_name = "JSON_LOG",
            help = "Read this file instead of the current canonical log; rotated files are not scanned"
        )]
        log: Option<PathBuf>,
        #[arg(
            long,
            value_name = "RFC3339",
            help = "Include events at or after this timestamp within the bounded tail sample"
        )]
        since: Option<String>,
        #[arg(
            long,
            value_name = "BYTES",
            help = "Tail read budget, including boundary probe; default 8 MiB, clamped to 1 byte–32 MiB"
        )]
        max_bytes: Option<u64>,
    },
    #[command(
        about = "Review all persistent and conversation permission rules without changing storage"
    )]
    Inventory {
        #[arg(long)]
        project: Option<PathBuf>,
        #[arg(long, value_name = "ABSOLUTE_PATH")]
        known_root: Vec<String>,
        #[arg(
            long,
            help = "Export raw structured records as JSON instead of a human-readable review"
        )]
        json: bool,
    },
    #[command(
        about = "Recover typed permission reviews from hash-verified history candidates; dry-run by default"
    )]
    RepairReview {
        #[arg(
            long,
            help = "Retry unavailable or incomplete recovered reviews; never replace approved reviews"
        )]
        retry_unavailable: bool,
        #[arg(
            long,
            help = "Back up and apply metadata-only repairs; stop all sessions and storage readers first"
        )]
        apply: bool,
        #[arg(
            long,
            help = "Print aggregate counts only as JSON, never history or candidate values"
        )]
        json: bool,
    },
    #[command(
        about = "Preview an explicit old-to-new permission transfer; never follows the old root's current symlink"
    )]
    Rebind {
        #[arg(long, value_name = "HISTORICAL_ABSOLUTE_PATH")]
        old_root: PathBuf,
        #[arg(long, value_name = "CANONICAL_DIRECTORY")]
        new_root: PathBuf,
        #[arg(
            long,
            value_name = "JSON_FILE",
            help = "Explicit hash candidates: {\"paths\":[\"/old/path\"],\"values\":[\"command text\"]}; never executed or persisted"
        )]
        candidates: Option<PathBuf>,
        #[arg(long, value_name = "FULL_RULE_ID")]
        select: Vec<String>,
        #[arg(long, requires_all = ["confirm", "select"], help = "Apply selected replacements with all sessions using this database stopped")]
        apply: bool,
        #[arg(long, requires = "apply", value_name = "PREVIEW_FINGERPRINT")]
        confirm: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum StorageAction {
    /// Print the session database path
    Path,
    /// Show aggregate database, row, and artifact statistics
    Stats {
        /// Emit JSON
        #[arg(long)]
        json: bool,
    },
    /// Show per-workspace file change record stores, largest first
    Snapshots {
        /// Emit JSON
        #[arg(long)]
        json: bool,
        /// Also list each holding session with its record count
        #[arg(long)]
        records: bool,
    },
    /// Check database and foreign-key integrity, and that every image and PDF
    /// the sessions refer to is intact in the media store
    Check,
    /// Checkpoint the write-ahead log
    Checkpoint {
        /// Truncate the WAL after checkpointing
        #[arg(long)]
        truncate: bool,
    },
    /// Reclaim a bounded number of freelist pages
    Vacuum {
        #[arg(long, default_value_t = 1024)]
        pages: u32,
    },
    /// List sessions with their last activity, size, and retention state
    Sessions {
        /// Only sessions for this working directory
        #[arg(long, value_name = "DIR")]
        directory: Option<String>,
        /// Emit JSON
        #[arg(long)]
        json: bool,
    },
    /// Demote sessions outside a keep policy, or the given session IDs, to the
    /// transcript tier
    ///
    /// Trimming releases the session's local file change records and removes
    /// retained tool output files, rewind archives, and large rich tool output
    /// records. The conversation stays and the session can still be resumed,
    /// so the images and PDFs it refers to stay in the media store. Without
    /// any --keep-* flag the configured storage.retention.trim policy applies.
    Trim {
        /// Session IDs to trim regardless of policy
        #[arg(value_name = "ID", conflicts_with_all = ["directory", "group_by"])]
        ids: Vec<String>,
        #[command(flatten)]
        policy: KeepPolicyArgs,
        #[command(flatten)]
        scope: PolicyScopeArgs,
        /// Show the plan without changing anything
        #[arg(long)]
        dry_run: bool,
        /// Emit the plan and outcomes as JSON
        #[arg(long)]
        json: bool,
    },
    /// Delete sessions outside a keep policy, or the given session IDs
    ///
    /// Without any --keep-* flag the configured storage.retention.forget
    /// policy applies. An empty policy is refused unless
    /// --unsafe-allow-remove-all is combined with --directory.
    Forget {
        /// Session IDs to delete regardless of policy
        #[arg(value_name = "ID", conflicts_with_all = ["directory", "group_by", "unsafe_allow_remove_all"])]
        ids: Vec<String>,
        #[command(flatten)]
        policy: KeepPolicyArgs,
        #[command(flatten)]
        scope: PolicyScopeArgs,
        /// Show the plan without changing anything
        #[arg(long)]
        dry_run: bool,
        /// Emit the plan and outcomes as JSON
        #[arg(long)]
        json: bool,
        /// Run prune afterwards when at least one session was forgotten
        #[arg(long)]
        prune: bool,
    },
    /// Reclaim space no session references: cleanup jobs, orphaned artifact
    /// directories, media files, the WAL, and freelist pages
    ///
    /// An image or PDF is removed once no session, archive, or database
    /// backup refers to it and it is seven days old. Backups are never
    /// removed, so the media only they refer to stays and is reported.
    Prune {
        /// Show what would be reclaimed without changing anything
        #[arg(long)]
        dry_run: bool,
        /// Emit JSON
        #[arg(long)]
        json: bool,
    },
    /// Report lifetime token spend, which outlives the sessions that produced it
    Usage {
        /// Only spend recorded within this duration, such as `30d`
        #[arg(long, value_name = "DURATION")]
        since: Option<RetentionDuration>,
        /// How to aggregate the rows
        #[arg(long, value_enum, default_value_t = UsageGrouping::Model)]
        group_by: UsageGrouping,
        /// Emit JSON
        #[arg(long)]
        json: bool,
        /// Delete recorded spend older than this duration instead of reporting
        #[arg(long, value_name = "DURATION", conflicts_with_all = ["since", "group_by"])]
        prune_older_than: Option<RetentionDuration>,
    },
    /// Keep sessions regardless of any policy
    Pin {
        #[arg(value_name = "ID", required = true)]
        ids: Vec<String>,
    },
    /// Make sessions subject to policies again
    Unpin {
        #[arg(value_name = "ID", required = true)]
        ids: Vec<String>,
    },
}

#[derive(Subcommand)]
pub enum UsageAction {
    /// Move the usage recorded under one name into another's, such as the
    /// history a rename left under the old name. A name is PROVIDER,
    /// PROVIDER:ACCOUNT, or decisions:NAME, embeddings:NAME or images:NAME.
    /// A PROVIDER merged into one of its own accounts moves only the usage
    /// recorded with no account, such as turns from before Caudra tracked
    /// accounts. Shows what would move and asks first, and backs up every
    /// row it changes
    Merge {
        /// The name the usage is recorded under
        from: UsageSubject,
        /// The name to move it to: one of the same kind, or an account of
        /// the provider FROM names
        into: UsageSubject,
        /// Move only the usage of models this glob matches, such as `claude-*`
        #[arg(long, value_name = "GLOB")]
        model: Option<String>,
        /// Move only the usage recorded before this time, which must not be
        /// later than now: RFC 3339, such as 2026-06-01T12:00:00Z, or a date,
        /// such as 2026-06-01, meaning its midnight UTC. A session's spend
        /// moves whole once its last save is before the time, a ledger hour
        /// once it ends by then, and a task with its turns once it closed
        /// before it. Account quota readings stay
        #[arg(long, value_name = "TIME")]
        before: Option<UsageCutoff>,
        /// Show what would move without changing anything
        #[arg(long)]
        dry_run: bool,
        /// Merge without asking
        #[arg(long)]
        yes: bool,
        /// Emit JSON
        #[arg(long)]
        json: bool,
    },
    /// Put back every row a merge changed, from the backup the merge printed
    Undo {
        /// The backup's name, or its path in the usage merge backups directory
        backup: PathBuf,
        /// Undo without asking
        #[arg(long)]
        yes: bool,
        /// Undo even though usage recorded since changed the rows the merge
        /// moved, losing that usage
        #[arg(long)]
        force: bool,
    },
}

/// How `storage usage` folds the hourly ledger rows together.
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageGrouping {
    Model,
    Provider,
    Project,
    /// Chat against what Caudra spent on its own: goals, compaction, titles.
    Purpose,
    Day,
    Month,
    Total,
}

/// Which sessions to keep, in `restic forget` terms. A session is kept when
/// it matches at least one rule. Durations are like `90d` or `2y5m7d3h`.
#[derive(Args, Debug, Default, Clone)]
pub struct KeepPolicyArgs {
    /// Keep the N most recently active sessions
    #[arg(long, value_name = "N")]
    pub keep_last: Option<u32>,
    /// For the last N hours with sessions, keep the newest session of each
    #[arg(long, value_name = "N")]
    pub keep_hourly: Option<u32>,
    /// For the last N days with sessions, keep the newest session of each
    #[arg(long, value_name = "N")]
    pub keep_daily: Option<u32>,
    /// For the last N ISO weeks with sessions, keep the newest session of each
    #[arg(long, value_name = "N")]
    pub keep_weekly: Option<u32>,
    /// For the last N months with sessions, keep the newest session of each
    #[arg(long, value_name = "N")]
    pub keep_monthly: Option<u32>,
    /// For the last N years with sessions, keep the newest session of each
    #[arg(long, value_name = "N")]
    pub keep_yearly: Option<u32>,
    /// Keep every session active within this duration
    #[arg(long, value_name = "DURATION")]
    pub keep_within: Option<RetentionDuration>,
    /// Keep hourly sessions active within this duration
    #[arg(long, value_name = "DURATION")]
    pub keep_within_hourly: Option<RetentionDuration>,
    /// Keep daily sessions active within this duration
    #[arg(long, value_name = "DURATION")]
    pub keep_within_daily: Option<RetentionDuration>,
    /// Keep weekly sessions active within this duration
    #[arg(long, value_name = "DURATION")]
    pub keep_within_weekly: Option<RetentionDuration>,
    /// Keep monthly sessions active within this duration
    #[arg(long, value_name = "DURATION")]
    pub keep_within_monthly: Option<RetentionDuration>,
    /// Keep yearly sessions active within this duration
    #[arg(long, value_name = "DURATION")]
    pub keep_within_yearly: Option<RetentionDuration>,
}

impl KeepPolicyArgs {
    /// `None` when no flag was given, so the configured policy applies.
    pub fn policy(&self) -> Option<KeepPolicy> {
        let policy = KeepPolicy {
            keep_last: self.keep_last,
            keep_hourly: self.keep_hourly,
            keep_daily: self.keep_daily,
            keep_weekly: self.keep_weekly,
            keep_monthly: self.keep_monthly,
            keep_yearly: self.keep_yearly,
            keep_within: self.keep_within,
            keep_within_hourly: self.keep_within_hourly,
            keep_within_daily: self.keep_within_daily,
            keep_within_weekly: self.keep_within_weekly,
            keep_within_monthly: self.keep_within_monthly,
            keep_within_yearly: self.keep_within_yearly,
        };
        (policy != KeepPolicy::default()).then_some(policy)
    }
}

#[derive(Args, Debug, Default, Clone)]
pub struct PolicyScopeArgs {
    /// Evaluate the policy per working directory, or across every session
    #[arg(long, value_name = "directory|none")]
    pub group_by: Option<GroupBy>,
    /// Only sessions for this working directory
    #[arg(long, value_name = "DIR")]
    pub directory: Option<String>,
    /// Allow an empty policy to act on every session matched by --directory
    #[arg(long, requires = "directory")]
    pub unsafe_allow_remove_all: bool,
}

#[derive(Subcommand)]
pub enum McpAction {
    /// Authenticate with an MCP server
    Auth {
        /// Server name from config
        server: String,
    },
    /// Remove stored OAuth credentials for an MCP server
    Logout {
        /// Server name from config
        server: String,
    },
}

#[derive(Subcommand)]
pub enum AuthAction {
    /// Authenticate with a provider (interactive if no provider specified)
    Login {
        /// Provider slug (e.g. zai, openai, xai). Omit for interactive selection. With
        /// --decision: a preset (typesafe, openai, google), custom, or a configured endpoint name.
        /// With --embedding: a preset (e.g. openai, gemini, ollama), custom, or a configured
        /// endpoint name. With --image: an image backend (e.g. bfl, fal, openai) or an
        /// [images.<name>] endpoint.
        provider: Option<String>,
        /// Authentication method: oauth or api-key for Anthropic, OpenAI, and xAI, oauth or import
        /// for copilot and copilot-enterprise
        #[arg(long, value_enum, requires = "provider")]
        method: Option<AuthMethod>,
        /// GitHub Enterprise hostname for copilot-enterprise (e.g. company or company.ghe.com)
        #[arg(long, requires = "provider")]
        hostname: Option<String>,
        /// Name to save the account under. Without it, a terminal asks whether to add an
        /// account or update an existing one. A new login is named after who it signs in as,
        /// and a login under a name already stored refreshes it.
        #[arg(long, requires = "provider")]
        name: Option<ProviderAccountName>,
        /// Set up a decision model endpoint instead of a chat provider
        #[arg(long, conflicts_with_all = ["method", "hostname", "name"])]
        decision: bool,
        /// Save the API key of an image generation backend instead
        #[arg(long, conflicts_with_all = ["method", "hostname", "name", "decision"])]
        image: bool,
        /// Set up an embedding model endpoint instead of a chat provider
        #[arg(long, conflicts_with_all = ["method", "hostname", "name", "decision", "image"])]
        embedding: bool,
    },
    /// Sign out of a provider account, or remove a decision or embedding endpoint or image key
    Logout {
        /// Provider slug (e.g. openai, xai), with --decision or --embedding an endpoint name,
        /// or with --image an image backend
        provider: String,
        /// Account to sign out of. May be left out when the provider has one.
        #[arg(conflicts_with_all = ["decision", "image", "embedding"])]
        name: Option<ProviderAccountName>,
        /// Sign out of every account of the provider
        #[arg(long, conflicts_with_all = ["name", "decision", "image", "embedding"])]
        all: bool,
        /// Remove a decision endpoint: its stored key and its providers.toml table
        #[arg(long)]
        decision: bool,
        /// Remove the saved key of an image backend
        #[arg(long, conflicts_with = "decision")]
        image: bool,
        /// Remove an embedding endpoint: its stored key and its providers.toml table
        #[arg(long, conflicts_with_all = ["decision", "image"])]
        embedding: bool,
    },
    /// Show every provider's accounts, the one in use, and their quota
    Status {
        /// Ask each subscription for its quota first, rather than showing the latest readings
        #[arg(long)]
        refresh: bool,
    },
    /// Choose the account a provider uses, or `auto` to let switching choose
    Use {
        /// Provider slug (e.g. anthropic, openai)
        provider: String,
        /// Account name, or `auto`
        provider_account: ProviderAccountSelection,
    },
    /// Rename a provider account
    Rename {
        /// Provider slug (e.g. anthropic, openai)
        provider: String,
        from: ProviderAccountName,
        to: ProviderAccountName,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum AuthMethod {
    Oauth,
    ApiKey,
    /// Copy a token from the gh CLI, the Copilot client, or the system keyring
    Import,
}

/// MCP names arrive already qualified (`server.tool`, `server.*`) and plugin
/// names may hold capitals, so both match exactly: only the remaining bare
/// names get the PascalCase rewrite.
pub fn normalize_tool_name(name: &str, plugin_tools: &[String]) -> Result<String> {
    if plugin_tools.iter().any(|tool| tool == name) {
        return Ok(name.to_owned());
    }
    let result = if name.contains('.') {
        name.to_owned()
    } else {
        let mut result = String::with_capacity(name.len() + 4);
        for (i, c) in name.chars().enumerate() {
            if c.is_ascii_uppercase() {
                if i > 0 {
                    result.push('_');
                }
                result.push(c.to_ascii_lowercase());
            } else {
                result.push(c);
            }
        }
        result
    };
    if !is_disableable_tool(&result, plugin_tools) {
        bail!(
            "unknown tool '{}'. Valid tools: {} (MCP tools use `server.tool` or `server.*`)",
            name,
            valid_tool_names(plugin_tools)
        );
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use std::net::Ipv6Addr;

    use super::*;
    use caudra_agent::peers::script::INVALID_LABEL;
    use caudra_agent::peers::topics::INVALID_PATTERN;
    use caudra_agent::peers::{INVALID_GROUP, INVALID_HANDLE};
    use clap::Command as ClapCommand;
    use test_case::test_case;

    const LOGS_NOT_PARSED: &str = "expected the logs subcommand";
    const UPDATE_NOT_PARSED: &str = "expected the update subcommand";
    const CONFIG_EXAMPLE_NOT_PARSED: &str = "expected the config example subcommand";
    const CONFIG_MIGRATE_NOT_PARSED: &str = "expected the config migrate subcommand";
    const MODELS_NOT_PARSED: &str = "expected the models subcommand";
    const TRIM_NOT_PARSED: &str = "expected the storage trim subcommand";
    const SNAPSHOTS_NOT_PARSED: &str = "expected the storage snapshots subcommand";
    const USAGE_MERGE_NOT_PARSED: &str = "expected the usage merge subcommand";
    const MODEL_SPEC: &str = "openai/gpt-5";
    const NODE_ID: &str = "node_38phrs88j1p40fz73ewyzqpehv";
    const LEGACY_NODE_ID: &str = "-AECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";
    const LEGACY_NODE_AS_NODE_ID: &str = "node_7r041061050r3gg28a1c60t3gf";
    const ATTACHED_SESSION: &str = "ses_01m232df0he19brhpvqh0g0vnj";
    const PROFILE: &str = "work";
    const OTHER_PROFILE: &str = "qa";
    const COMPUTER: &str = "web-test";
    const NODE_ARCHIVE: &str = "node.tar.gz";
    const NODE_SHA: &str = "abababababababababababababababababababababababababababababababab";
    const TEMPLATE_ID: &str = "pc_01m232df0he19brhpvqh0g0vnj";
    const COMPUTER_IMAGE: &str = "dev-ubuntu";
    const LINKED_NODE: &str = "4b1d-9c2e";
    const START_SUBCOMMAND: &str = "start";
    const NODE_FLAG: &str = "--node";
    const SESSION_FLAGS: [&str; 4] = ["--yolo", "--model", "--ephemeral", "--allowed-tools"];
    const PROJECT_DIR: &str = "/work/app";
    const EXTENSION_DIR: &str = "/work/extension";
    const COOKIES_FILE: &str = "/work/cookies.txt";
    const COOKIE_DOMAIN: &str = "example.com";
    const OTHER_COOKIE_DOMAIN: &str = "example.org";
    const HUB: &str = "office";
    const PERMISSIONS_NOT_PARSED: &str = "expected permission rebind subcommand";
    const PERMISSION_DATABASE: &str = "/explicit-copy/caudra.db";
    const MESSAGE_NOT_PARSED: &str = "expected a message subcommand";
    const MESSAGING_NAME: &str = "peer_ci-watcher";
    const NAME_IN_A_SPACE: &str = "Release/peer_ci-watcher";
    const MESSAGE_TEXT: &str = "Nightly build failed";
    const SENDER_LABEL: &str = "nightly-ci";
    const GROUP_NAME: &str = "reviewers";
    const GROUP_TOPIC: &str = "ci.*";
    const WORK_NAME: &str = "steady-maple-wren";
    const WORK_PROVIDER_ACCOUNT: &str = "work";
    const PROVIDER_ACCOUNT_LOGOUT_NOT_PARSED: &str = "expected an account logout";
    const AGENT_ALIAS: &str = "builder";
    const AGENT_CWD: &str = "/tmp/builder";
    const AGENT_PROFILE: &str = "reviewer";
    const AGENT_NOT_PARSED: &str = "expected an agents create or edit";
    const HUB_PROFILE_ID: &str = "fwp_01m232df0he19brhpvqh0g0vnj";
    const HUB_PROFILE_NAME: &str = "Python";
    const PRESETS: &str = "github@1+development@1";
    const POLICY_FILE: &str = "/work/policy.json";
    const MACHINE_PROFILE: &str = "node_38phrs88j1p40fz73ewyzqpehv:dev:python";
    const MACHINE_PROFILE_NAME: &str = "dev:python";
    const PLUGIN_TOOL: &str = "probe_tool";
    const CAPITALIZED_PLUGIN_TOOL: &str = "ProbeTool";

    #[test_case(&["--print", "--model", MODEL_SPEC, "--effort", "high"], true ; "request_flags")]
    #[test_case(&["--print", "--json-schema", "{}", "--output-format", "json", "--dry-run"], true ; "dry_run")]
    #[test_case(&["--print", "--space", "Acme"], true ; "space")]
    #[test_case(&[], false ; "not_printing")]
    #[test_case(&["--print", "--allowed-tools", "bash"], false ; "tools")]
    #[test_case(&["--print", "--continue"], false ; "session")]
    #[test_case(&["--print", "--autopilot"], false ; "autopilot")]
    #[test_case(&["--print", "--output-format", "stream-json"], false ; "stream_json")]
    #[test_case(&["--print", "models"], false ; "subcommand")]
    fn bare_only_accepts_what_shapes_one_request(flags: &[&str], accepted: bool) {
        let args = ["caudra", "--bare"].iter().chain(flags);
        let parsed = Cli::parse_validated(args.map(OsString::from));
        assert_eq!(parsed.is_ok_and(|cli| cli.bare), accepted);
    }

    #[test_case("--effort=high" ; "effort")]
    #[test_case("--thinking=adaptive" ; "thinking")]
    #[test_case("--json-schema={}" ; "json_schema")]
    #[test_case("--dry-run" ; "dry_run")]
    #[test_case("--include-reasoning" ; "include_reasoning")]
    fn a_request_flag_needs_its_mode(flag: &str) {
        assert!(Cli::parse_validated(["caudra", flag].map(OsString::from)).is_err());
    }

    #[test_case(&[], true; "private_tab_only")]
    #[test_case(&["--model", "custom/model", "--account", "anthropic:auto"], true; "model_and_account")]
    #[test_case(&["--space", "Acme"], true; "space")]
    #[test_case(&["--continue"], false; "no_resume")]
    #[test_case(&["--session", ATTACHED_SESSION], false; "no_saved_session")]
    #[test_case(&["--ephemeral"], false; "no_temp_database")]
    #[test_case(&["--prompt", "secret"], false; "no_command_line_prompt")]
    #[test_case(&["--print"], false; "interactive_only")]
    #[test_case(&["--yolo"], false; "no_permission_bypass")]
    #[test_case(&["serve"], false; "no_subcommand")]
    fn incognito_only_accepts_interactive_model_selection(flags: &[&str], accepted: bool) {
        let args = ["caudra", "--incognito"]
            .into_iter()
            .chain(flags.iter().copied());
        let parsed = Cli::parse_validated(args.map(OsString::from));
        assert_eq!(parsed.is_ok_and(|cli| cli.incognito), accepted);
    }

    #[test]
    fn a_tui_selects_no_hub_and_keeps_the_link_subcommand() {
        assert!(Cli::try_parse_from(["caudra", "--link", HUB]).is_err());
        let cli = Cli::try_parse_from(["caudra", "link", "list"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Link {
                action: Some(LinkAction::List),
                ..
            })
        ));
    }

    #[test_case(&["caudra", "--auto"]; "root_auto")]
    #[test_case(&["caudra", "acp", "--auto"]; "acp_auto")]
    #[test_case(&["caudra", "--auto", "acp"]; "auto_before_acp")]
    #[test_case(&["caudra", "-p", "--auto", "--prompt", "hello"]; "print_auto")]
    fn auto_flag_is_global(args: &[&str]) {
        let cli = Cli::try_parse_from(args).and_then(Cli::validate).unwrap();
        assert_eq!(cli.permission_mode_override(), Some(PermissionMode::Auto));
    }

    #[test_case(&["caudra", "--auto", "--yolo"]; "root_conflict")]
    #[test_case(&["caudra", "acp", "--auto", "--yolo"]; "acp_conflict")]
    #[test_case(&["caudra", "--auto", "acp", "--yolo"]; "cross_scope_conflict")]
    #[test_case(&["caudra", "--yolo", "acp", "--auto"]; "reverse_cross_scope_conflict")]
    #[test_case(&["caudra", "--auto", "acp", "--dangerously-skip-permissions"]; "cross_scope_alias_conflict")]
    #[test_case(&["caudra", "--auto", "--dangerously-skip-permissions"]; "alias_conflict")]
    fn auto_and_yolo_are_mutually_exclusive(args: &[&str]) {
        assert_eq!(
            Cli::try_parse_from(args)
                .and_then(Cli::validate)
                .err()
                .map(|error| error.kind()),
            Some(ErrorKind::ArgumentConflict)
        );
    }

    #[test_case(&["caudra", "serve"], IpAddr::V4(Ipv4Addr::LOCALHOST), BUILD_PORT ; "defaults")]
    #[test_case(&["caudra", "serve", "--bind", "::1", "--port", "0"], IpAddr::V6(Ipv6Addr::LOCALHOST), 0 ; "ipv6_loopback_any_port")]
    #[test_case(&["caudra", "serve", "--bind", "0.0.0.0"], IpAddr::V4(Ipv4Addr::UNSPECIFIED), BUILD_PORT ; "every_ipv4_address")]
    #[test_case(&["caudra", "serve", "--bind", "::"], IpAddr::V6(Ipv6Addr::UNSPECIFIED), BUILD_PORT ; "every_address")]
    #[test_case(&["caudra", "serve", "--bind", "100.64.0.2"], IpAddr::V4(Ipv4Addr::new(100, 64, 0, 2)), BUILD_PORT ; "tailnet_address")]
    fn serve_listens_on_the_address_given(args: &[&str], ip: IpAddr, expected_port: u16) {
        let cli = Cli::try_parse_from(args).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Serve { action: None, bind, port, replace: false, no_startup_link: false, no_open: false }) if bind == ip && port == expected_port
        ));
    }

    #[test_case(&["caudra", "serve", "pair"], ServeAction::Pair { node: false, interface: None } ; "pair_device")]
    #[test_case(&["caudra", "serve", "install", "--bind", "127.0.0.1", "--port", "0", "--yes"], ServeAction::Install { yes: true, bind: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)), port: Some(0) }; "install_on_requested_socket")]
    #[test_case(&["caudra", "serve", "pair", "--interface", "tailscale0"], ServeAction::Pair { node: false, interface: Some("tailscale0".to_owned()) } ; "pair_device_at_an_interface")]
    #[test_case(&["caudra", "serve", "pair", "--node"], ServeAction::Pair { node: true, interface: None } ; "pair_node")]
    #[test_case(&["caudra", "serve", "nodes", "list"], ServeAction::Nodes { action: NodesAction::List } ; "list_nodes")]
    #[test_case(&["caudra", "serve", "restart"], ServeAction::Restart { migrate:false } ; "restart")]
    #[test_case(&["caudra", "serve", "restart", "--migrate"], ServeAction::Restart { migrate:true } ; "restart_and_migrate")]
    #[test_case(
        &["caudra", "serve", "nodes", "remove", NODE_ID],
        ServeAction::Nodes { action: NodesAction::Remove { id: NODE_ID.to_owned() } } ;
        "remove_node"
    )]
    #[test_case(
        &["caudra", "serve", "nodes", "revoke", NODE_ID],
        ServeAction::Nodes { action: NodesAction::Revoke { id: NODE_ID.to_owned() } } ;
        "revoke_node"
    )]
    #[test_case(
        &["caudra", "serve", "nodes", "grant", NODE_ID, "sessions", "mail:wake"],
        ServeAction::Nodes { action: NodesAction::Grant { id: NODE_ID.to_owned(), scopes: vec!["sessions".to_owned(), "mail:wake".to_owned()], none: false } } ;
        "grant_node"
    )]
    #[test_case(
        &["caudra", "serve", "nodes", "grant", NODE_ID, "--none"],
        ServeAction::Nodes { action: NodesAction::Grant { id: NODE_ID.to_owned(), scopes: Vec::new(), none: true } } ;
        "grant_no_scope"
    )]
    #[test_case(&["caudra", "serve", "firewall", "list", "--json"], ServeAction::Firewall { action: HubFirewallAction::List { json: true } } ; "list_hub_profiles")]
    #[test_case(
        &["caudra", "serve", "firewall", "create", HUB_PROFILE_NAME, "--policy", PRESETS, "--all"],
        ServeAction::Firewall { action: HubFirewallAction::Create { name: HUB_PROFILE_NAME.to_owned(), rules: HubFirewallRules { policy: Some(PRESETS.to_owned()), policy_file: None }, all: true } } ;
        "create_hub_profile_for_all_machines"
    )]
    #[test_case(
        &["caudra", "serve", "firewall", "edit", HUB_PROFILE_ID, "--policy-file", POLICY_FILE, "--confirm"],
        ServeAction::Firewall { action: HubFirewallAction::Edit { id: HUB_PROFILE_ID.to_owned(), name: None, rules: HubFirewallRules { policy: None, policy_file: Some(PathBuf::from(POLICY_FILE)) }, confirm: true } } ;
        "edit_hub_profile_rules_from_a_file"
    )]
    #[test_case(
        &["caudra", "serve", "firewall", "assign", HUB_PROFILE_ID, NODE_ID, "self"],
        ServeAction::Firewall { action: HubFirewallAction::Assign { id: HUB_PROFILE_ID.to_owned(), nodes: vec![NODE_ID.to_owned(), "self".to_owned()], all: false } } ;
        "assign_hub_profile"
    )]
    #[test_case(
        &["caudra", "serve", "firewall", "withdraw", HUB_PROFILE_ID, "--all"],
        ServeAction::Firewall { action: HubFirewallAction::Withdraw { id: HUB_PROFILE_ID.to_owned(), nodes: Vec::new(), all: true } } ;
        "withdraw_hub_profile_from_all_machines"
    )]
    #[test_case(
        &["caudra", "serve", "firewall", "import", MACHINE_PROFILE],
        ServeAction::Firewall { action: HubFirewallAction::Import { profile: MachineProfile { node: NODE_ID.to_owned(), name: MACHINE_PROFILE_NAME.to_owned() }, name: None } } ;
        "import_a_machine_profile_whose_name_has_a_colon"
    )]
    fn serve_actions_ask_the_running_server(args: &[&str], expected: ServeAction) {
        let cli = Cli::try_parse_from(args).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Serve {
                action: Some(action),
                ..
            }) if action == expected
        ));
    }

    #[test_case(&["assign", HUB_PROFILE_ID], ErrorKind::MissingRequiredArgument ; "assign_to_nobody")]
    #[test_case(&["withdraw", HUB_PROFILE_ID, NODE_ID, "--all"], ErrorKind::ArgumentConflict ; "withdraw_from_some_and_all")]
    #[test_case(&["create", HUB_PROFILE_NAME, "--policy", PRESETS, "--policy-file", POLICY_FILE], ErrorKind::ArgumentConflict ; "rules_twice")]
    #[test_case(&["import", NODE_ID], ErrorKind::ValueValidation ; "import_without_a_name")]
    fn hub_firewall_refuses_unclear_commands(args: &[&str], expected: ErrorKind) {
        let args = ["caudra", "serve", "firewall"].iter().chain(args);
        assert_eq!(
            Cli::try_parse_from(args).err().map(|error| error.kind()),
            Some(expected)
        );
    }

    #[test_case(&["caudra", "node", "restart"], NodeAction::Restart ; "restart")]
    #[test_case(&["caudra", "node", "uninstall"], NodeAction::Uninstall ; "uninstall")]
    #[test_case(
        &["caudra", "node", "install", "--root", PROJECT_DIR, "--root", EXTENSION_DIR, "--hub", HUB, "--name", PROFILE, "--yes"],
        NodeAction::Install {
            yes: true,
            roots: vec![PathBuf::from(PROJECT_DIR), PathBuf::from(EXTENSION_DIR)],
            hubs: vec![HUB.to_owned()],
            name: Some(PROFILE.parse().unwrap()),
        } ;
        "install_with_roots_hubs_and_name"
    )]
    fn node_actions_parse(args: &[&str], expected: NodeAction) {
        let cli = Cli::try_parse_from(args).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Node {
                action: Some(action),
                ..
            }) if action == expected
        ));
    }

    #[test]
    fn computer_forwarding_requires_two_immutable_ids() {
        const FLAG: &str = "--forward-computer";
        let hub = NodeId::generate();
        let id = ComputerId::generate();
        let parse = |value: &str| Cli::try_parse_from(["caudra", "node", FLAG, value]);
        let cli = parse(&format!("{hub}:{id}")).unwrap();
        assert!(
            matches!(cli.command, Some(Command::Node { forwarding, .. }) if forwarding == [(hub, id)])
        );
        assert!(parse(&format!("{id}:{hub}")).is_err());
        assert!(parse(&format!("{hub}:*")).is_err());
        assert!(parse(&format!("{hub}:{id}:extra")).is_err());
    }

    #[test]
    fn a_node_run_still_takes_its_flags_without_an_action() {
        let cli =
            Cli::try_parse_from(["caudra", "node", "--root", PROJECT_DIR, "--hub", HUB]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Node { action: None, roots, hubs, name: None, invitation_file: None, forwarding })
                if roots == [PathBuf::from(PROJECT_DIR)] && hubs == [HUB] && forwarding.is_empty()
        ));
    }

    #[test]
    fn a_node_action_refuses_the_flags_of_a_node_run() {
        let refused = Cli::try_parse_from(["caudra", "node", "--root", PROJECT_DIR, "restart"]);
        assert_eq!(
            refused.err().map(|error| error.kind()),
            Some(ErrorKind::ArgumentConflict)
        );
    }

    #[test_case("20/day" => Some((Some(20.0), None, BudgetPeriod::Day)) ; "dollars")]
    #[test_case("$2.50 / week" => Some((Some(2.5), None, BudgetPeriod::Week)) ; "dollars_with_a_sign")]
    #[test_case("5000000 tokens/month" => Some((None, Some(5_000_000), BudgetPeriod::Month)) ; "tokens")]
    #[test_case("20" => None ; "no_period")]
    #[test_case("20/year" => None ; "unknown_period")]
    #[test_case("much/day" => None ; "no_number")]
    fn a_budget_parses(value: &str) -> Option<(Option<f64>, Option<u64>, BudgetPeriod)> {
        budget(value).map(|budget| (budget.usd, budget.tokens, budget.per))
    }

    #[test]
    fn memory_collections_parses_as_a_list() {
        let cli = Cli::try_parse_from(["caudra", "memory", "collections"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Memory {
                action: MemoryAction::Collections
            })
        ));
    }

    #[test_case(&["list", "--json"], BrowserAction::List { json: true } ; "list")]
    #[test_case(&["stop", PROFILE, OTHER_PROFILE], BrowserAction::Stop { profiles: vec![PROFILE.to_owned(), OTHER_PROFILE.to_owned()], all: false } ; "stop_two")]
    #[test_case(&["stop", "--all"], BrowserAction::Stop { profiles: Vec::new(), all: true } ; "stop_all")]
    fn browser_actions_parse(args: &[&str], expected: BrowserAction) {
        let args = ["caudra", "browser"].iter().chain(args);

        assert!(matches!(
            Cli::try_parse_from(args).unwrap().command,
            Some(Command::Browser { action }) if action == expected
        ));
    }

    #[test_case(&["caudra", "browser", "stop"], ErrorKind::MissingRequiredArgument ; "nothing_named")]
    #[test_case(&["caudra", "browser", "stop", PROFILE, "--all"], ErrorKind::ArgumentConflict ; "a_name_and_all")]
    fn a_browser_stop_names_browsers_or_all(args: &[&str], refusal: ErrorKind) {
        assert_eq!(
            Cli::try_parse_from(args).err().map(|error| error.kind()),
            Some(refusal)
        );
    }

    #[test_case(&["caudra", "browser", "profile", "list", "--json"], BrowserProfileAction::List { json: true } ; "list")]
    #[test_case(&["caudra", "browser", "profile", "create", PROFILE], BrowserProfileAction::Create { name: PROFILE.to_owned() } ; "create")]
    #[test_case(&["caudra", "browser", "profile", "delete", PROFILE], BrowserProfileAction::Delete { name: PROFILE.to_owned() } ; "delete")]
    #[test_case(&["caudra", "browser", "profile", "use", PROFILE, "--project", PROJECT_DIR], BrowserProfileAction::Use { name: Some(PROFILE.to_owned()), project: Some(PathBuf::from(PROJECT_DIR)) } ; "use_in_a_project")]
    #[test_case(&["caudra", "browser", "profile", "use"], BrowserProfileAction::Use { name: None, project: None } ; "use_its_own")]
    #[test_case(&["caudra", "browser", "profile", "extensions", PROFILE, "--add", EXTENSION_DIR, "--remove", PROJECT_DIR], BrowserProfileAction::Extensions { name: PROFILE.to_owned(), add: vec![PathBuf::from(EXTENSION_DIR)], remove: vec![PathBuf::from(PROJECT_DIR)] } ; "extensions")]
    fn browser_profile_actions_parse(args: &[&str], expected: BrowserProfileAction) {
        let cli = Cli::try_parse_from(args).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Browser { action: BrowserAction::Profile { action } }) if action == expected
        ));
    }

    #[test_case(&["caudra", "browser", "profile", "cookies", "import", PROFILE, "--from", COOKIES_FILE, "--domain", COOKIE_DOMAIN, "--domain", OTHER_COOKIE_DOMAIN, "--yes"], Some(PROFILE), None, true ; "into_a_named_profile_without_asking")]
    #[test_case(&["caudra", "browser", "profile", "cookies", "import", "--project", PROJECT_DIR, "--from", COOKIES_FILE, "--domain", COOKIE_DOMAIN, "--domain", OTHER_COOKIE_DOMAIN], None, Some(PROJECT_DIR), false ; "into_a_projects_profile")]
    fn browser_cookie_imports_parse(
        args: &[&str],
        name: Option<&str>,
        project: Option<&str>,
        yes: bool,
    ) {
        let expected = BrowserCookiesAction::Import {
            name: name.map(str::to_owned),
            project: project.map(PathBuf::from),
            from: PathBuf::from(COOKIES_FILE),
            domains: vec![COOKIE_DOMAIN.to_owned(), OTHER_COOKIE_DOMAIN.to_owned()],
            yes,
        };

        assert!(matches!(
            Cli::try_parse_from(args).unwrap().command,
            Some(Command::Browser {
                action: BrowserAction::Profile {
                    action: BrowserProfileAction::Cookies { action }
                }
            }) if action == expected
        ));
    }

    #[test_case(&["caudra", "computer", "list", "--json"], ComputerAction::List { json: true } ; "list")]
    #[test_case(&["caudra", "computer", "create", COMPUTER, "--image", COMPUTER_IMAGE], ComputerAction::Create { name: COMPUTER.to_owned(), image: COMPUTER_IMAGE.to_owned(), cpus: None, memory_mib: None, disk_gib: None, network: None, restrict_admin: false } ; "create_with_defaults")]
    #[test_case(&["caudra", "computer", "create", COMPUTER, "--image", COMPUTER_IMAGE, "--cpus", "4", "--memory-mib", "8192", "--disk-gib", "32", "--network", "none", "--restrict-admin"], ComputerAction::Create { name: COMPUTER.to_owned(), image: COMPUTER_IMAGE.to_owned(), cpus: Some(4), memory_mib: Some(8192), disk_gib: Some(32), network: Some(ComputerNetworkArg::None), restrict_admin: true } ; "create_with_settings")]
    #[test_case(&["caudra", "computer", "admin", COMPUTER, "restricted"], ComputerAction::Admin { name: COMPUTER.to_owned(), access: ComputerAdminArg::Restricted } ; "admin")]
    #[test_case(&["caudra", "computer", "start", COMPUTER], ComputerAction::Start { name: COMPUTER.to_owned() } ; "start")]
    #[test_case(&["caudra", "computer", "stop", COMPUTER], ComputerAction::Stop { name: COMPUTER.to_owned() } ; "stop")]
    #[test_case(&["caudra", "computer", "move", COMPUTER, "laptop:dev", "--to", LINKED_NODE, "--yes", "--json"], ComputerAction::Move(TransferArgs { names: vec![COMPUTER.into(), "laptop:dev".into()], to: LINKED_NODE.into(), yes:true,json:true }) ; "transfer_move")]
    #[test_case(&["caudra", "computer", "copy", COMPUTER,"--to",LINKED_NODE,"--name","second","--fork"], ComputerAction::Copy { transfer:TransferArgs { names: vec![COMPUTER.into()], to: LINKED_NODE.into(), yes:false,json:false },name:Some("second".into()),fork:true } ; "transfer_copy")]
    #[test_case(&["caudra", "computer", "template","copy", COMPUTER,"--to",LINKED_NODE,"--yes","--fork","--json"], ComputerAction::Template {action:TemplateCommand::Copy { name:COMPUTER.into(),to:LINKED_NODE.into(),yes:true,fork:true },json:true} ; "transfer_template_fork")]
    #[test_case(&["caudra", "computer", "template", "mirrors", COMPUTER,"--remove", LINKED_NODE,"--yes"], ComputerAction::Template {action:TemplateCommand::Mirrors { name:COMPUTER.into(),remove:Some(LINKED_NODE.into()),yes:true },json:false} ; "transfer_stop_mirror")]
    #[test_case(&["caudra", "computer", "update", COMPUTER, "--restart-followers"], ComputerAction::Update { names: vec![COMPUTER.to_owned()], all: false, stage_node: None, download_node: false, for_computer: None, restart_node: None, sha256: None, restart_followers: true, json: false } ; "update")]
    #[test_case(&["caudra", "computer", "update", "--all", "--json"], ComputerAction::Update { names: Vec::new(), all: true, stage_node: None, download_node: false, for_computer: None, restart_node: None, sha256: None, restart_followers: false, json: true } ; "update_all")]
    #[test_case(&["caudra", "computer", "update", "--stage-node", NODE_ARCHIVE, "--sha256", NODE_SHA], ComputerAction::Update { names: Vec::new(), all: false, stage_node: Some(PathBuf::from(NODE_ARCHIVE)), download_node: false, for_computer: None, restart_node: None, sha256: Some([0xab; 32]), restart_followers: false, json: false } ; "stage_node")]
    #[test_case(&["caudra", "computer", "update", "--download-node"], ComputerAction::Update { names: Vec::new(), all: false, stage_node: None, download_node: true, for_computer: None, restart_node: None, sha256: None, restart_followers: false, json: false } ; "download_node")]
    #[test_case(&["caudra", "computer", "update", "--stage-node", NODE_ARCHIVE, "--sha256", NODE_SHA, "--for-computer", TEMPLATE_ID], ComputerAction::Update { names: Vec::new(), all: false, stage_node: Some(PathBuf::from(NODE_ARCHIVE)), download_node: false, for_computer: Some(TEMPLATE_ID.parse().unwrap()), restart_node: None, sha256: Some([0xab; 32]), restart_followers: false, json: false } ; "stage_node_for_a_computer")]
    #[test_case(&["caudra", "computer", "update", "--stage-node", NODE_ARCHIVE, "--sha256", NODE_SHA, "--for-computer", TEMPLATE_ID, "--restart-node", "4"], ComputerAction::Update { names: Vec::new(), all: false, stage_node: Some(PathBuf::from(NODE_ARCHIVE)), download_node: false, for_computer: Some(TEMPLATE_ID.parse().unwrap()), restart_node: Some(4), sha256: Some([0xab; 32]), restart_followers: false, json: false } ; "restart_node_only")]
    #[test_case(&["caudra", "computer", "set", COMPUTER, "--cpus", "8", "--disk-gib", "64", "--next-start"], ComputerAction::Set { name: COMPUTER.to_owned(), cpus: Some(8), memory_mib: None, disk_gib: Some(64), restart: false, next_start: true, dry_run: false } ; "set")]
    #[test_case(&["caudra", "computer", "set", COMPUTER, "--memory-mib", "8192", "--restart", "--dry-run"], ComputerAction::Set { name: COMPUTER.to_owned(), cpus: None, memory_mib: Some(8192), disk_gib: None, restart: true, next_start: false, dry_run: true } ; "set_with_a_restart")]
    #[test_case(&["caudra", "computer", "sessions", COMPUTER, "--json"], ComputerAction::Sessions { computer: COMPUTER.to_owned(), session: None, json: true } ; "sessions")]
    #[test_case(&["caudra", "computer", "rm", "--stop", COMPUTER], ComputerAction::Rm { name: COMPUTER.to_owned(), stop: true } ; "rm_stop")]
    #[test_case(&["caudra", "computer", "exec", COMPUTER, "--", "ls", "-la", "/"], ComputerAction::Exec { name: COMPUTER.to_owned(), command: vec!["ls".to_owned(), "-la".to_owned(), "/".to_owned()] } ; "exec")]
    #[test_case(&["caudra", "computer", "shell", COMPUTER], ComputerAction::Shell { name: COMPUTER.to_owned() } ; "shell")]
    #[test_case(&["caudra", "computer", "install-kernel", "--yes"], ComputerAction::InstallKernel { yes: true } ; "install_kernel")]
    #[test_case(&["caudra", "computer", "cp", "notes.txt", "web-test:/home/ubuntu/notes.txt"], ComputerAction::Cp { source: CopyEnd::Here(PathBuf::from("notes.txt")), destination: CopyEnd::Computer { name: COMPUTER.to_owned(), path: "/home/ubuntu/notes.txt".to_owned() } } ; "cp_into")]
    #[test_case(&["caudra", "computer", "cp", "web-test:out.log", "./a:b"], ComputerAction::Cp { source: CopyEnd::Computer { name: COMPUTER.to_owned(), path: "out.log".to_owned() }, destination: CopyEnd::Here(PathBuf::from("./a:b")) } ; "cp_out_to_a_path_with_a_colon")]
    #[test_case(&["caudra", "computer", "cp", "Dev:x", "c:"], ComputerAction::Cp { source: CopyEnd::Here(PathBuf::from("Dev:x")), destination: CopyEnd::Here(PathBuf::from("c:")) } ; "cp_between_paths_here")]
    fn computer_actions_parse(args: &[&str], expected: ComputerAction) {
        assert!(matches!(
            Cli::parse_validated(args.iter().map(OsString::from)).unwrap().command,
            Some(Command::Computer { node: None, action }) if action == expected
        ));
    }

    #[test_case(&["caudra", "computer", "--node", LINKED_NODE, "stop", COMPUTER] ; "before_the_subcommand")]
    #[test_case(&["caudra", "computer", "stop", COMPUTER, "--node", LINKED_NODE] ; "after_it")]
    fn a_computer_command_names_a_linked_machine(args: &[&str]) {
        assert!(matches!(
            Cli::parse_validated(args.iter().map(OsString::from)).unwrap().command,
            Some(Command::Computer { node: Some(node), action: ComputerAction::Stop { .. } }) if node == LINKED_NODE
        ));
    }

    /// The session flags still parse after a computer subcommand, and stay out of its help.
    #[test]
    fn computer_help_leaves_out_the_session_flags() {
        let cli = Cli::parse_validated(
            [
                "caudra", "computer", "start", COMPUTER, "--yolo", "--model", MODEL_SPEC,
            ]
            .map(OsString::from),
        )
        .unwrap();
        let mut command = Cli::parsing_command();
        command.build();
        let help = command
            .find_subcommand_mut(COMPUTER_COMMAND)
            .and_then(|computer| computer.find_subcommand_mut(START_SUBCOMMAND))
            .unwrap()
            .render_long_help()
            .to_string();

        assert!(cli.yolo);
        assert_eq!(cli.model.as_deref(), Some(MODEL_SPEC));
        assert!(help.contains(NODE_FLAG), "{help}");
        for flag in SESSION_FLAGS {
            assert!(!help.contains(flag), "{flag} in {help}");
        }
    }

    #[test_case(&["caudra", "computer", "exec", COMPUTER] ; "exec_without_a_command")]
    #[test_case(&["caudra", "computer", "update", "--stage-node", NODE_ARCHIVE] ; "stage_without_digest")]
    #[test_case(&["caudra", "computer", "update", "--stage-node", NODE_ARCHIVE, "--sha256", NODE_SHA, "--restart-node", "4"] ; "restart_without_id")]
    #[test_case(&["caudra", "computer", "update", "--all", "--restart-node", "4"] ; "no_bulk_node_restart")]
    #[test_case(&["caudra", "computer", "update", "--all", "--for-computer", TEMPLATE_ID] ; "no_package_update_for_staging_target")]
    #[test_case(&["caudra", "computer", "update", "--stage-node", NODE_ARCHIVE, "--sha256", NODE_SHA, "--for-computer", COMPUTER] ; "stage_for_name")]
    #[test_case(&["caudra", "computer", "update", "--stage-node", NODE_ARCHIVE, "--sha256", "abcd"] ; "stage_short_digest")]
    #[test_case(&["caudra", "computer", "update", "--stage-node", NODE_ARCHIVE, "--sha256", NODE_SHA, "--all"] ; "stage_with_bulk_upgrade")]
    #[test_case(&["caudra", "computer", "update", COMPUTER, "--stage-node", NODE_ARCHIVE, "--sha256", NODE_SHA] ; "stage_with_package_upgrade")]
    #[test_case(&["caudra", "computer", "update", COMPUTER, "--download-node"] ; "download_with_package_upgrade")]
    #[test_case(&["caudra", "computer", "update", "--download-node", "--stage-node", NODE_ARCHIVE, "--sha256", NODE_SHA] ; "download_with_staging")]
    #[test_case(&["caudra", "computer", "exec", COMPUTER, "ls"] ; "exec_without_the_separator")]
    #[test_case(&["caudra", "computer", "create", COMPUTER] ; "create_without_an_image")]
    #[test_case(&["caudra", "computer", "create", COMPUTER, "--image", COMPUTER_IMAGE, "--network", "private"] ; "unknown_network")]
    #[test_case(&["caudra", "computer", "template", "draft", COMPUTER, "--image", COMPUTER_IMAGE] ; "draft_without_digest")]
    #[test_case(&["caudra", "computer", "template", "link", COMPUTER, "--template", TEMPLATE_ID] ; "link_without_reviewed_version")]
    #[test_case(&["caudra", "computer", "template", "seal", TEMPLATE_ID] ; "seal_without_revision")]
    #[test_case(&["caudra", "computer", "template", "preview", TEMPLATE_ID, "--revision", "4", "--system", "0"] ; "invalid_system")]
    #[test_case(&["caudra", "computer", "template", "publish", TEMPLATE_ID, "--revision", "4", "--system", "1", "--notes", "test"] ; "publish_without_confirmation")]
    #[test_case(&["caudra", "computer", "template", "pin", COMPUTER, "--revision", "2", "--version", "1"] ; "pin_by_reusable_name")]
    fn bad_computer_commands_are_refused(args: &[&str]) {
        assert!(Cli::try_parse_from(args).is_err());
    }

    #[test_case(&["caudra", "computer", "--node", LINKED_NODE, "update", "--stage-node", NODE_ARCHIVE, "--sha256", NODE_SHA] ; "before_update")]
    #[test_case(&["caudra", "computer", "update", "--node", LINKED_NODE, "--stage-node", NODE_ARCHIVE, "--sha256", NODE_SHA] ; "after_update")]
    #[test_case(&["caudra", "computer", "--node", LINKED_NODE, "update", "--download-node"] ; "download_on_a_linked_machine")]
    fn staging_is_local_only(args: &[&str]) {
        assert!(
            Cli::parse_validated(args.iter().map(OsString::from))
                .is_err_and(|error| error.to_string().contains(super::STAGE_NODE_CONFLICT))
        );
    }

    #[test_case(&["caudra", "browser", "profile", "cookies", "import", PROFILE, "--from", COOKIES_FILE] ; "without_a_domain")]
    #[test_case(&["caudra", "browser", "profile", "cookies", "import", PROFILE, "--project", PROJECT_DIR, "--from", COOKIES_FILE, "--domain", COOKIE_DOMAIN] ; "into_a_name_and_a_project")]
    fn a_cookie_import_names_a_domain_and_one_profile(args: &[&str]) {
        assert!(Cli::try_parse_from(args).is_err());
    }

    #[test_case(&["caudra", "connect"], None ; "enable")]
    #[test_case(&["caudra", "connect", "--yes"], None ; "enable_without_prompting")]
    #[test_case(&["caudra", "connect", "status"], Some(ConnectAction::Status) ; "status")]
    #[test_case(&["caudra", "connect", "disable"], Some(ConnectAction::Disable) ; "disable")]
    #[test_case(&["caudra", "connect", "forget"], Some(ConnectAction::Forget) ; "forget")]
    #[test_case(&["caudra", "connect", "rotate"], Some(ConnectAction::Rotate { yes: false }) ; "rotate")]
    #[test_case(&["caudra", "connect", "rotate", "--yes"], Some(ConnectAction::Rotate { yes: true }) ; "rotate_without_prompting")]
    fn connect_actions_parse(args: &[&str], expected: Option<ConnectAction>) {
        let cli = Cli::try_parse_from(args).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Connect { action, .. }) if action == expected
        ));
    }

    #[test_case("auto"; "automatic")]
    #[test_case("eu"; "europe")]
    #[test_case("us"; "united_states")]
    fn connect_accepts_location_and_confirmation(choice: &str) {
        let cli =
            Cli::try_parse_from(["caudra", "connect", "--location", choice, "--yes"]).unwrap();
        assert!(
            matches!(cli.command, Some(Command::Connect { location: Some(location), yes: true, action: None }) if location.as_str() == choice)
        );
    }

    #[test_case(&["caudra", "serve", "nodes", "grant", NODE_ID]; "no_scope_without_none")]
    #[test_case(&["caudra", "serve", "nodes", "grant", NODE_ID, "sessions", "--none"]; "scopes_and_none")]
    fn grant_refuses_an_ambiguous_scope_list(args: &[&str]) {
        assert!(Cli::try_parse_from(args).is_err());
    }

    #[test_case(&["caudra", "connect", "--location", "asia"]; "unknown_location")]
    #[test_case(&["caudra", "connect", "status", "--location", "eu"]; "status_with_location")]
    fn connect_refuses_invalid_location_arguments(args: &[&str]) {
        assert!(Cli::try_parse_from(args).is_err());
    }

    #[test]
    fn connect_takes_no_unknown_action() {
        let error = Cli::try_parse_from(["caudra", "connect", "enable"])
            .err()
            .expect("an unknown connect action is refused");
        assert_eq!(error.kind(), ErrorKind::InvalidSubcommand);
    }

    #[test]
    fn serve_pair_takes_no_server_options() {
        let error = Cli::try_parse_from(["caudra", "serve", "--port", "0", "pair"])
            .err()
            .expect("server options before pair are refused");
        assert_eq!(error.kind(), ErrorKind::ArgumentConflict);
    }

    #[test]
    fn serve_pair_node_takes_no_interface() {
        let error = Cli::try_parse_from([
            "caudra",
            "serve",
            "pair",
            "--node",
            "--interface",
            "tailscale0",
        ])
        .err()
        .expect("a node invitation names no interface");
        assert_eq!(error.kind(), ErrorKind::ArgumentConflict);
    }

    #[test_case("localhost", NAME_NOT_ADDRESS ; "name_for_loopback")]
    #[test_case("box.tailnet.ts.net", NAME_NOT_ADDRESS ; "other_name")]
    #[test_case("::ffff:127.0.0.1", IPV4_MAPPED ; "ipv4_mapped_loopback")]
    fn serve_points_other_spellings_at_an_address(bind: &str, message: &str) {
        let error = Cli::try_parse_from(["caudra", "serve", "--bind", bind])
            .err()
            .expect("the spelling is refused");
        assert!(error.to_string().contains(message), "{error}");
    }

    #[test_case("stats"; "stats")]
    #[test_case("export"; "export")]
    fn decision_log_filters_are_preserved(action: &str) {
        let cli = Cli::try_parse_from(["caudra", "decisions", action, "--feature", "permission"])
            .unwrap();
        assert!(matches!(cli.command, Some(Command::Decisions {
            action: DecisionAction::Stats { feature: Some(feature) }
                | DecisionAction::Export { feature: Some(feature) },
        }) if feature == "permission"));
    }

    #[test_case(false; "requires_confirmation")]
    #[test_case(true; "confirmed")]
    fn decision_log_purge_requires_confirmation(confirmed: bool) {
        let mut args = vec!["caudra", "decisions", "purge"];
        if confirmed {
            args.push("--yes");
        }
        assert_eq!(Cli::try_parse_from(args).is_ok(), confirmed);
    }

    #[test_case(&[], false; "default")]
    #[test_case(&["--no-snapshots"], true; "tui")]
    #[test_case(&["--print", "--no-snapshots"], true; "print")]
    #[test_case(&["--print", "--input-format", "stream-json", "--no-snapshots"], true; "sdk")]
    #[test_case(&["--no-snapshots", "acp"], true; "before_acp")]
    #[test_case(&["acp", "--no-snapshots"], true; "after_acp")]
    fn no_snapshots_is_global(args: &[&str], expected: bool) {
        let cli = Cli::try_parse_from(["caudra"].into_iter().chain(args.iter().copied())).unwrap();
        assert_eq!(cli.no_snapshots, expected);
    }

    #[test_case(false; "human_proposals")]
    #[test_case(true; "json_proposals")]
    fn permission_discover_parses_read_only_project_and_sample_options(json: bool) {
        let mut args = vec![
            "caudra",
            "permissions",
            "discover",
            "--project",
            "/historical/project",
            "--limit",
            "3",
            "--since",
            "2026-01-01T00:00:00Z",
            "--database",
            PERMISSION_DATABASE,
        ];
        if json {
            args.push("--json");
        }
        let cli = Cli::try_parse_from(args).unwrap();
        assert!(matches!(cli.command, Some(Command::Permissions {
            database: Some(path), action: PermissionAction::Discover { project: Some(_), limit: Some(3), since: Some(_), json: actual }
        }) if actual == json && path.to_str() == Some(PERMISSION_DATABASE)));
    }

    #[test_case("--apply"; "no_apply_mode")]
    #[test_case("--install"; "no_automatic_installation")]
    fn permission_discovery_cannot_install_rules(flag: &str) {
        assert!(Cli::try_parse_from(["caudra", "permissions", "discover", flag]).is_err());
    }

    #[test_case(false; "before_subcommand")]
    #[test_case(true; "after_subcommand")]
    fn permission_database_selection_is_global_to_permission_subcommands(after: bool) {
        let args = if after {
            vec![
                "caudra",
                "permissions",
                "repair-review",
                "--retry-unavailable",
                "--database",
                PERMISSION_DATABASE,
            ]
        } else {
            vec![
                "caudra",
                "permissions",
                "--database",
                PERMISSION_DATABASE,
                "repair-review",
                "--retry-unavailable",
            ]
        };
        let cli = Cli::try_parse_from(args).unwrap();
        assert!(matches!(cli.command, Some(Command::Permissions {
            database: Some(path), action: PermissionAction::RepairReview { retry_unavailable: true, apply: false, .. }
        }) if path.to_str() == Some(PERMISSION_DATABASE)));
    }

    #[test_case(false; "human_by_default")]
    #[test_case(true; "json_export")]
    fn permission_inventory_output_mode(json: bool) {
        let mut args = vec!["caudra", "permissions", "inventory"];
        if json {
            args.push("--json");
        }
        let cli = Cli::try_parse_from(args).unwrap();
        assert!(
            matches!(cli.command, Some(Command::Permissions { action: PermissionAction::Inventory { json: actual, .. }, .. }) if actual == json)
        );
    }

    #[test_case(false; "dry_run_by_default")]
    #[test_case(true; "explicit_apply")]
    fn permission_review_repair_requires_explicit_apply(apply: bool) {
        let mut args = vec!["caudra", "permissions", "repair-review", "--json"];
        if apply {
            args.push("--apply");
        }
        let cli = Cli::try_parse_from(args).unwrap();
        assert!(
            matches!(cli.command, Some(Command::Permissions { action: PermissionAction::RepairReview { apply: actual, json: true, retry_unavailable: false }, .. }) if actual == apply)
        );
    }

    #[test]
    fn permission_audit_parses_bounded_read_only_options() {
        let cli = Cli::try_parse_from([
            "caudra",
            "permissions",
            "audit",
            "--log",
            "sample.log",
            "--since",
            "2026-01-01T00:00:00Z",
            "--max-bytes",
            "1024",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Permissions {
                action: PermissionAction::Audit {
                    log: Some(_),
                    since: Some(_),
                    max_bytes: Some(1024)
                },
                ..
            })
        ));
        assert!(Cli::try_parse_from(["caudra", "permissions", "audit", "--apply"]).is_err());
    }

    #[test]
    fn permission_rebind_defaults_to_preview() {
        let cli = Cli::try_parse_from([
            "caudra",
            "permissions",
            "rebind",
            "--old-root",
            "/old",
            "--new-root",
            "/new",
        ])
        .unwrap();
        let Some(Command::Permissions {
            action:
                PermissionAction::Rebind {
                    apply,
                    confirm,
                    select,
                    ..
                },
            ..
        }) = cli.command
        else {
            panic!("{PERMISSIONS_NOT_PARSED}");
        };
        assert!(!apply);
        assert!(confirm.is_none());
        assert!(select.is_empty());
    }

    #[test_case(vec!["--apply"]; "apply_without_selection_and_confirmation")]
    #[test_case(vec!["--apply", "--select", "rule"]; "apply_without_confirmation")]
    #[test_case(vec!["--apply", "--confirm", "fingerprint"]; "apply_without_selection")]
    #[test_case(vec!["--confirm", "fingerprint"]; "confirmation_without_apply")]
    fn permission_rebind_apply_requires_explicit_review(extra: Vec<&str>) {
        let mut args = vec![
            "caudra",
            "permissions",
            "rebind",
            "--old-root",
            "/old",
            "--new-root",
            "/new",
        ];
        args.extend(extra);
        assert!(Cli::try_parse_from(args).is_err());
    }

    #[test_case("FileRead", "file_read")]
    #[test_case("Shell", "shell")]
    #[test_case("Code", "code")]
    #[test_case("ExecutionEnvironment", "execution_environment")]
    #[test_case("image_generate", "image_generate"; "snake_passthrough")]
    fn normalize_tool_name_valid_inputs(input: &str, expected: &str) {
        assert_eq!(normalize_tool_name(input, &[]).unwrap(), expected);
    }

    #[test_case(PLUGIN_TOOL; "plugin_tool")]
    #[test_case(CAPITALIZED_PLUGIN_TOOL; "plugin_tool_keeps_its_capitals")]
    fn normalize_tool_name_accepts_plugin_tools(name: &str) {
        let plugin_tools = [PLUGIN_TOOL.to_owned(), CAPITALIZED_PLUGIN_TOOL.to_owned()];
        assert_eq!(normalize_tool_name(name, &plugin_tools).unwrap(), name);
    }

    #[test]
    fn normalize_tool_name_refuses_a_plugin_tool_with_plugins_off() {
        assert!(normalize_tool_name(PLUGIN_TOOL, &[]).is_err());
    }

    #[test]
    fn normalize_tool_name_error_lists_plugin_tools() {
        let error = normalize_tool_name("NonExistentTool", &[PLUGIN_TOOL.to_owned()])
            .unwrap_err()
            .to_string();
        assert!(error.contains(PLUGIN_TOOL), "{error}");
    }

    #[test]
    fn the_logs_subcommand_defaults_to_a_bounded_non_following_read() {
        let cli = Cli::try_parse_from(["caudra", "logs"]).unwrap();
        let Some(Command::Logs {
            follow,
            level,
            lines,
            json,
        }) = cli.command
        else {
            panic!("{LOGS_NOT_PARSED}");
        };
        assert!(!follow);
        assert!(!json);
        assert_eq!(lines, DEFAULT_LOG_LINES);
        assert!(matches!(level, LogLevel::Info));
    }

    #[test]
    fn the_logs_subcommand_takes_short_flags() {
        let cli = Cli::try_parse_from(["caudra", "logs", "-f", "-l", "warn", "-n", "10"]).unwrap();
        let Some(Command::Logs {
            follow,
            level,
            lines,
            ..
        }) = cli.command
        else {
            panic!("{LOGS_NOT_PARSED}");
        };
        assert!(follow);
        assert_eq!(lines, 10);
        assert!(matches!(level, LogLevel::Warn));
    }

    #[test]
    fn the_logs_subcommand_rejects_an_unknown_level() {
        assert!(Cli::try_parse_from(["caudra", "logs", "--level", "chatty"]).is_err());
    }

    #[test_case(&["caudra", "config", "example"], true ; "config_example")]
    #[test_case(&["caudra", "update"], true ; "update")]
    #[test_case(&["caudra", "config", "files"], true ; "config_files")]
    #[test_case(&["caudra", "logs"], true ; "logs")]
    #[test_case(&["caudra", "rollback"], true ; "rollback")]
    #[test_case(&["caudra", "models"], false ; "models")]
    #[test_case(&["caudra", "tools"], false ; "tools")]
    fn only_settings_free_commands_run_without_config(args: &[&str], expected: bool) {
        let cli = Cli::try_parse_from(args).unwrap();
        assert_eq!(
            cli.command.as_ref().map(Command::runs_without_config),
            Some(expected)
        );
    }

    #[test_case("auto", UpdateChannel::Auto; "auto")]
    #[test_case("stable", UpdateChannel::Stable; "stable")]
    #[test_case("preview", UpdateChannel::Preview; "preview")]
    fn update_channel_is_explicit(value: &str, expected: UpdateChannel) {
        let cli = Cli::try_parse_from(["caudra", "update", "--channel", value]).unwrap();
        let Some(Command::Update { channel, .. }) = cli.command else {
            panic!("{UPDATE_NOT_PARSED}");
        };
        assert_eq!(channel, Some(expected));
    }

    #[cfg(windows)]
    #[test]
    fn update_rollback_is_exclusive_with_release_selection() {
        let cli = Cli::try_parse_from(["caudra", "update", "--rollback"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Update { rollback: true, .. })
        ));
        assert!(
            Cli::try_parse_from(["caudra", "update", "--rollback", "--channel", "preview"])
                .is_err()
        );
    }

    #[test_case("nightly"; "unsupported_channel")]
    #[test_case(""; "empty_channel")]
    fn update_rejects_unknown_channel(value: &str) {
        assert!(Cli::try_parse_from(["caudra", "update", "--channel", value]).is_err());
    }

    #[test_case(&["caudra", "update"], false, false; "plain")]
    #[test_case(&["caudra", "update", "--show-script", "-y"], true, true; "show_script_confirmed")]
    #[test_case(&["caudra", "update", "-y", "--no-color"], false, true; "legacy_flags")]
    fn update_parses_review_flags(args: &[&str], expected_show_script: bool, expected_yes: bool) {
        let cli = Cli::try_parse_from(args).unwrap();
        let Some(Command::Update {
            show_script, yes, ..
        }) = cli.command
        else {
            panic!("{UPDATE_NOT_PARSED}");
        };
        assert_eq!((show_script, yes), (expected_show_script, expected_yes));
    }

    #[test_case(&[], files::CAUDRA.name ; "caudra_toml_by_default")]
    #[test_case(&["mcp"], files::MCP.name ; "stem")]
    #[test_case(&["mcp.toml"], files::MCP.name ; "file_name")]
    fn config_example_takes_a_file_by_stem_or_name(extra: &[&str], expected: &str) {
        let args = ["caudra", "config", "example"].iter().chain(extra);
        let Some(Command::Config {
            action: ConfigAction::Example { file },
        }) = Cli::try_parse_from(args).unwrap().command
        else {
            panic!("{CONFIG_EXAMPLE_NOT_PARSED}");
        };
        assert_eq!(file.name, expected);
    }

    #[test_case(&[], false, false ; "global_only")]
    #[test_case(&["--project"], true, false ; "project")]
    #[test_case(&["--dry-run"], false, true ; "dry_run")]
    #[test_case(&["--project", "--dry-run"], true, true ; "project_dry_run")]
    fn config_migrate_parses_its_flags(extra: &[&str], project: bool, dry_run: bool) {
        let args = ["caudra", "config", "migrate"].iter().chain(extra);
        let command = Cli::try_parse_from(args).unwrap().command.unwrap();

        assert!(command.upgrades_config_itself());
        assert!(command.runs_without_config());
        let Command::Config {
            action:
                ConfigAction::Migrate {
                    project: parsed_project,
                    dry_run: parsed_dry_run,
                },
        } = command
        else {
            panic!("{CONFIG_MIGRATE_NOT_PARSED}");
        };
        assert_eq!((parsed_project, parsed_dry_run), (project, dry_run));
    }

    #[test_case(&["caudra", "config", "files"] ; "config_files")]
    #[test_case(&["caudra", "tools"] ; "tools")]
    fn other_commands_take_the_startup_upgrade(args: &[&str]) {
        let command = Cli::try_parse_from(args).unwrap().command.unwrap();

        assert!(!command.upgrades_config_itself());
    }

    #[test_case("init.lua" ; "file_without_a_reference")]
    #[test_case("settings" ; "unknown_name")]
    fn config_example_rejects_other_files(file: &str) {
        let error = Cli::try_parse_from(["caudra", "config", "example", file])
            .err()
            .unwrap();
        assert_eq!(error.kind(), ErrorKind::InvalidValue);
    }

    #[test_case(&["caudra", "models"], false, None ; "plain_listing")]
    #[test_case(&["caudra", "models", "--jobs"], true, None ; "jobs")]
    #[test_case(
        &["caudra", "--model", MODEL_SPEC, "models", "--jobs"],
        true,
        Some(MODEL_SPEC)
        ; "global_model_before_subcommand"
    )]
    #[test_case(
        &["caudra", "models", "--jobs", "-m", MODEL_SPEC],
        true,
        Some(MODEL_SPEC)
        ; "global_model_after_subcommand"
    )]
    fn models_modes_use_the_global_model_option(
        args: &[&str],
        expected_jobs: bool,
        expected_model: Option<&str>,
    ) {
        let cli = Cli::try_parse_from(args).unwrap();
        let Some(Command::Models { jobs, .. }) = cli.command else {
            panic!("{MODELS_NOT_PARSED}");
        };

        assert_eq!(jobs, expected_jobs);
        assert_eq!(cli.model.as_deref(), expected_model);
    }

    #[test_case(&[], None; "list_models")]
    #[test_case(&["refresh"], Some(ModelsAction::Refresh); "refresh_models")]
    #[test_case(&["speed"], Some(ModelsAction::Speed { json: false, action: None }); "list_speeds")]
    #[test_case(&["speed", "--json"], Some(ModelsAction::Speed { json: true, action: None }); "list_speeds_json")]
    #[test_case(&["speed", "reset", "3"], Some(ModelsAction::Speed { json: false, action: Some(SpeedAction::Reset {endpoint_id: Some(3), all: false}) }); "reset_endpoint")]
    #[test_case(&["speed", "reset", "--all"], Some(ModelsAction::Speed { json: false, action: Some(SpeedAction::Reset {endpoint_id: None, all: true}) }); "reset_all")]
    fn models_action(args: &[&str], expected: Option<ModelsAction>) {
        let cli = Cli::try_parse_from(["caudra", "models"].into_iter().chain(args.iter().copied()))
            .unwrap();
        let Some(Command::Models {
            jobs: false,
            action,
        }) = cli.command
        else {
            panic!("{MODELS_NOT_PARSED}")
        };
        assert_eq!(action, expected);
    }

    #[test_case(&[], ErrorKind::MissingRequiredArgument; "neither")]
    #[test_case(&["3", "--all"], ErrorKind::ArgumentConflict; "both")]
    fn models_speed_reset_requires_one_target(args: &[&str], expected: ErrorKind) {
        let error = Cli::try_parse_from(
            ["caudra", "models", "speed", "reset"]
                .into_iter()
                .chain(args.iter().copied()),
        )
        .err()
        .unwrap();
        assert_eq!(error.kind(), expected);
    }

    #[test]
    fn normalize_tool_name_rejects_unknown() {
        let result = normalize_tool_name("NonExistentTool", &[]);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("unknown tool"));
    }

    #[test_case("MultiEdit"; "removed_lua_tool")]
    #[test_case("PythonExecution"; "folded_into_code")]
    fn normalize_tool_name_rejects_removed_tools(name: &str) {
        assert!(normalize_tool_name(name, &[]).is_err());
    }

    #[test]
    fn system_prompt_profile_parses_and_conflicts_with_raw_override() {
        let cli = Cli::try_parse_from(["caudra", "--system-prompt-profile", "review"]).unwrap();
        assert_eq!(cli.system_prompt_profile.as_deref(), Some("review"));
        assert!(
            Cli::try_parse_from([
                "caudra",
                "--system-prompt-profile",
                "review",
                "--system-prompt",
                "raw",
            ])
            .is_err()
        );
    }

    #[test_case("ci-watcher", Some(MESSAGING_NAME); "bare")]
    #[test_case(MESSAGING_NAME, Some(MESSAGING_NAME); "prefixed")]
    #[test_case("9lives", Some("peer_9lives"); "leading_digit")]
    #[test_case("CI-watcher", None; "uppercase")]
    #[test_case("-watcher", None; "leading_hyphen")]
    #[test_case("@ci-watcher", None; "address_prefix")]
    fn messaging_name_is_validated_while_parsing(name: &str, parsed: Option<&str>) {
        let flag = format!("--name={name}");
        match Cli::try_parse_from(["caudra", flag.as_str()]) {
            Ok(cli) => assert_eq!(cli.name.as_deref(), parsed),
            Err(error) => {
                assert_eq!(parsed, None);
                assert!(error.to_string().contains(INVALID_HANDLE), "{error}");
            }
        }
    }

    #[test_case(&["--name", "ci-watcher"]; "name")]
    #[test_case(&["--topic", "ci.*"]; "topic")]
    #[test_case(&["--group", GROUP_NAME]; "group")]
    #[test_case(&["--receive-broadcasts"]; "broadcasts")]
    fn messaging_flags_belong_to_interactive_sessions(flags: &[&str]) {
        let args = ["caudra"].iter().chain(flags).chain(&["--print"]);
        assert_eq!(
            Cli::try_parse_from(args).err().map(|error| error.kind()),
            Some(ErrorKind::ArgumentConflict)
        );
    }

    #[test_case(&["--topic=ci.*", "--topic=deploy.**"], Some(&["ci.*", "deploy.**"][..]); "repeated_patterns")]
    #[test_case(&["--topic=CI"], None; "invalid_pattern")]
    #[test_case(&["--topic=ci.**.failures"], None; "inner_tail_wildcard")]
    fn topic_patterns_are_validated_while_parsing(flags: &[&str], expected: Option<&[&str]>) {
        match Cli::try_parse_from(["caudra"].iter().chain(flags)) {
            Ok(cli) => assert_eq!(
                Some(cli.topics),
                expected.map(|topics| topics.iter().map(|topic| (*topic).to_owned()).collect())
            ),
            Err(error) => {
                assert!(expected.is_none());
                assert!(error.to_string().contains(INVALID_PATTERN), "{error}");
            }
        }
    }

    #[test_case(&[]; "interactive")]
    #[test_case(&["--print"]; "print")]
    #[test_case(&["--print", "--input-format", "stream-json"]; "sdk")]
    fn autopilot_flag_parses_outside_acp(flags: &[&str]) {
        let args = ["caudra", AUTOPILOT_FLAG].iter().chain(flags);
        let cli = Cli::try_parse_from(args).and_then(Cli::validate).unwrap();
        assert!(cli.autopilot);
    }

    #[test]
    fn autopilot_flag_is_refused_with_acp() {
        let error = Cli::try_parse_from(["caudra", AUTOPILOT_FLAG, "acp"])
            .and_then(Cli::validate)
            .err()
            .unwrap();
        assert_eq!(error.kind(), ErrorKind::ArgumentConflict);
        assert!(error.to_string().contains(ACP_CONFLICT), "{error}");
    }

    #[test_case(GROUP_NAME, true; "lowercase_words")]
    #[test_case("Reviewers", false; "uppercase")]
    #[test_case("ci_reviewers", false; "underscore")]
    #[test_case("Release/Reviewers", false; "uppercase_in_a_space")]
    fn group_names_are_validated_while_parsing(name: &str, valid: bool) {
        let flag = format!("--group={name}");
        for args in [
            vec!["caudra", flag.as_str()],
            vec!["caudra", "message", "group", "show", name],
            vec!["caudra", "message", "work", "list", flag.as_str()],
        ] {
            match Cli::try_parse_from(&args) {
                Ok(_) => assert!(valid, "{args:?}"),
                Err(error) => {
                    assert!(!valid, "{error}");
                    assert!(error.to_string().contains(INVALID_GROUP), "{error}");
                }
            }
        }
    }

    #[test_case(&["create", GROUP_NAME], false; "create_without_topic")]
    #[test_case(&["create", GROUP_NAME, "--topic", GROUP_TOPIC], true; "create_with_topic")]
    #[test_case(&["create", GROUP_NAME, "--topic", GROUP_TOPIC, "--concurrency", "2", "--attempts", "5", "--backlog", "10"], true; "create_with_policy")]
    #[test_case(&["update", GROUP_NAME], false; "update_without_change")]
    #[test_case(&["update", GROUP_NAME, "--json"], false; "update_with_only_json")]
    #[test_case(&["update", GROUP_NAME, "--attempts", "5"], true; "update_attempts")]
    #[test_case(&["update", GROUP_NAME, "--topic", GROUP_TOPIC, "--backlog", "10"], true; "update_topics_and_backlog")]
    fn group_commands_require_what_they_change(flags: &[&str], valid: bool) {
        let args = ["caudra", "message", "group"].iter().chain(flags);
        assert_eq!(
            Cli::try_parse_from(args).err().map(|error| error.kind()),
            (!valid).then_some(ErrorKind::MissingRequiredArgument)
        );
    }

    #[test_case("--concurrency", MAX_CONCURRENCY; "concurrency")]
    #[test_case("--attempts", MAX_ATTEMPTS; "attempts")]
    #[test_case("--backlog", MAX_BACKLOG; "backlog")]
    fn group_policy_is_bounded_while_parsing(flag: &str, max: u32) {
        let parse = |value: u32| {
            let value = value.to_string();
            let args = [
                "caudra",
                "message",
                "group",
                "update",
                GROUP_NAME,
                flag,
                value.as_str(),
            ];
            Cli::try_parse_from(args).err().map(|error| error.kind())
        };
        assert_eq!(parse(max), None);
        assert_eq!(parse(0), Some(ErrorKind::ValueValidation));
        assert_eq!(parse(max + 1), Some(ErrorKind::ValueValidation));
    }

    #[test]
    fn work_state_values_are_the_storage_names() {
        for state in WorkStateArg::value_variants() {
            let value = state.to_possible_value().unwrap();
            assert_eq!(WorkState::from(*state).as_str(), value.get_name());
        }
    }

    #[test]
    fn work_list_parses_its_filters() {
        let args = [
            "caudra", "message", "work", "list", "--group", GROUP_NAME, "--state", "pending",
            "--state", "failed", "--before", WORK_NAME,
        ];
        let Some(Command::Message {
            action:
                MessageAction::Work {
                    action:
                        WorkAction::List {
                            group,
                            states,
                            limit,
                            before,
                            json,
                        },
                },
        }) = Cli::try_parse_from(args).unwrap().command
        else {
            panic!("{MESSAGE_NOT_PARSED}");
        };
        assert_eq!(group.as_deref(), Some(GROUP_NAME));
        assert_eq!(states, [WorkStateArg::Pending, WorkStateArg::Failed]);
        assert_eq!(limit, DEFAULT_MESSAGE_LIMIT);
        assert_eq!(before.as_deref(), Some(WORK_NAME));
        assert!(!json);
    }

    #[test_case(&["--topic", "ci.failures"], true; "concrete_topic")]
    #[test_case(&["--topic", "Release/ci.failures"], true; "topic_of_a_space")]
    #[test_case(&["--topic", "ci.*"], false; "wildcard")]
    #[test_case(&["--topic", "Release/ci.*"], false; "wildcard_in_a_space")]
    #[test_case(&[], false; "no_topic")]
    fn message_publish_needs_one_concrete_topic(flags: &[&str], valid: bool) {
        let args = ["caudra", "message", "publish"]
            .iter()
            .chain(flags)
            .chain(&[MESSAGE_TEXT]);
        assert_eq!(Cli::try_parse_from(args).is_ok(), valid);
    }

    #[test_case(&[], true; "bare")]
    #[test_case(&["--json"], false; "unknown_flag")]
    fn message_check_takes_no_arguments(flags: &[&str], valid: bool) {
        let args = ["caudra", "message", "check"].iter().chain(flags);
        let parsed = Cli::try_parse_from(args).ok().map(|cli| cli.command);
        assert_eq!(parsed.is_some(), valid, "{}", flags.join(" "));
        if let Some(command) = parsed {
            assert!(
                matches!(
                    command,
                    Some(Command::Message {
                        action: MessageAction::Check
                    })
                ),
                "{MESSAGE_NOT_PARSED}"
            );
        }
    }

    #[test_case("ci-watcher", MESSAGING_NAME; "bare_name")]
    #[test_case(MESSAGING_NAME, MESSAGING_NAME; "prefixed_name")]
    #[test_case("@ci-watcher", MESSAGING_NAME; "address")]
    #[test_case("Release/ci-watcher", NAME_IN_A_SPACE; "name_in_a_space")]
    #[test_case("@Release/ci-watcher", NAME_IN_A_SPACE; "address_in_a_space")]
    fn message_send_takes_a_name_with_or_without_its_prefix(to: &str, parsed: &str) {
        let args = ["caudra", "message", "send", "--to", to, MESSAGE_TEXT];
        let Some(Command::Message {
            action: MessageAction::Send { to, message, .. },
        }) = Cli::try_parse_from(args).unwrap().command
        else {
            panic!("{MESSAGE_NOT_PARSED}");
        };
        assert_eq!(to.as_deref(), Some(parsed));
        assert_eq!(message.from, DEFAULT_LABEL);
        assert_eq!(message.text.as_deref(), Some(MESSAGE_TEXT));
    }

    #[test]
    fn message_send_takes_a_session_id() {
        let session = SessionId::generate().to_string();
        let args = [
            "caudra",
            "message",
            "send",
            "--to-session",
            &session,
            MESSAGE_TEXT,
        ];
        let Some(Command::Message {
            action: MessageAction::Send { to, to_session, .. },
        }) = Cli::try_parse_from(args).unwrap().command
        else {
            panic!("{MESSAGE_NOT_PARSED}");
        };
        assert_eq!(to, None);
        assert_eq!(to_session.map(|id| id.to_string()), Some(session));
    }

    #[test_case(false, ErrorKind::MissingRequiredArgument; "neither")]
    #[test_case(true, ErrorKind::ArgumentConflict; "both")]
    fn message_send_takes_one_recipient(both: bool, kind: ErrorKind) {
        let session = SessionId::generate().to_string();
        let recipients = ["--to", MESSAGING_NAME, "--to-session", &session];
        let args = ["caudra", "message", "send"]
            .into_iter()
            .chain(recipients.into_iter().filter(|_| both))
            .chain([MESSAGE_TEXT]);
        assert_eq!(
            Cli::try_parse_from(args).err().map(|error| error.kind()),
            Some(kind)
        );
    }

    #[test_case(SENDER_LABEL, true; "plain_label")]
    #[test_case("", false; "empty_label")]
    #[test_case("nightly\u{1b}ci", false; "control_character")]
    fn message_sender_label_is_validated_while_parsing(label: &str, valid: bool) {
        let flag = format!("--from={label}");
        match Cli::try_parse_from(["caudra", "message", "broadcast", flag.as_str()]) {
            Ok(Cli {
                command:
                    Some(Command::Message {
                        action: MessageAction::Broadcast { message },
                    }),
                ..
            }) => {
                assert!(valid);
                assert_eq!(message.from, label);
                assert!(message.text.is_none());
            }
            Ok(_) => panic!("{MESSAGE_NOT_PARSED}"),
            Err(error) => {
                assert!(!valid);
                assert!(error.to_string().contains(INVALID_LABEL), "{error}");
            }
        }
    }

    #[test_case(&["--topic", "ci.*", "--broadcast"]; "topic_and_broadcasts")]
    #[test_case(&["--topic", "ci.*", "--with", MESSAGING_NAME]; "topic_and_name")]
    #[test_case(&["--broadcast", "--with", MESSAGING_NAME]; "broadcasts_and_name")]
    fn message_log_takes_one_filter(flags: &[&str]) {
        let args = ["caudra", "message", "log"].iter().chain(flags);
        assert_eq!(
            Cli::try_parse_from(args).err().map(|error| error.kind()),
            Some(ErrorKind::ArgumentConflict)
        );
    }

    #[test_case(&[], Some(DEFAULT_MESSAGE_LIMIT); "default_limit")]
    #[test_case(&["-n", "1000"], Some(1000); "largest_limit")]
    #[test_case(&["-n", "0"], None; "zero")]
    #[test_case(&["--limit", "1001"], None; "over_the_limit")]
    fn message_log_limit_is_bounded(flags: &[&str], expected: Option<u32>) {
        let args = ["caudra", "message", "log"].iter().chain(flags);
        let limit = Cli::try_parse_from(args).ok().map(|cli| match cli.command {
            Some(Command::Message {
                action: MessageAction::Log { limit, .. },
            }) => limit,
            _ => panic!("{MESSAGE_NOT_PARSED}"),
        });
        assert_eq!(limit, expected);
    }

    /// Naming a session is how its change records get released by hand, so
    /// the IDs must reach `trim` and must not be silently mixed with a scope
    /// that selects a different set of sessions.
    #[test]
    fn trim_accepts_session_ids_and_rejects_a_conflicting_scope() {
        const SESSION_ID: &str = "CessP4gmzDyKuw7PHSTkd";

        let cli = Cli::try_parse_from(["caudra", "storage", "trim", SESSION_ID]).unwrap();
        let Some(Command::Storage {
            action: StorageAction::Trim { ids, .. },
        }) = cli.command
        else {
            panic!("{TRIM_NOT_PARSED}");
        };
        assert_eq!(ids, vec![SESSION_ID.to_owned()]);
        assert!(
            Cli::try_parse_from([
                "caudra",
                "storage",
                "trim",
                SESSION_ID,
                "--directory",
                "/tmp"
            ])
            .is_err()
        );
    }

    #[test_case(&[], false; "stores_only")]
    #[test_case(&["--records"], true; "with_holders")]
    fn storage_snapshots_lists_holders_only_when_asked(args: &[&str], expected: bool) {
        let cli = Cli::try_parse_from(
            ["caudra", "storage", "snapshots"]
                .into_iter()
                .chain(args.iter().copied()),
        )
        .unwrap();
        let Some(Command::Storage {
            action: StorageAction::Snapshots { records, .. },
        }) = cli.command
        else {
            panic!("{SNAPSHOTS_NOT_PARSED}");
        };
        assert_eq!(records, expected);
    }

    #[test_case(&["anthropic:default", "anthropic:anthropic"], None; "accounts")]
    #[test_case(&["decisions:decision", "decisions:qwen", "--model", "qwen*"], Some("qwen*"); "some_models_of_an_endpoint")]
    fn usage_merge_reads_its_names(args: &[&str], expected_model: Option<&str>) {
        let cli = Cli::try_parse_from(
            ["caudra", "usage", "merge"]
                .into_iter()
                .chain(args.iter().copied()),
        )
        .unwrap();
        let Some(Command::Usage {
            action: UsageAction::Merge {
                from, into, model, ..
            },
        }) = cli.command
        else {
            panic!("{USAGE_MERGE_NOT_PARSED}");
        };
        assert_eq!(from.to_string(), args[0]);
        assert_eq!(into.to_string(), args[1]);
        assert_eq!(model.as_deref(), expected_model);
    }

    #[test_case("decisions"; "a_bare_class")]
    #[test_case("anthropic:"; "no_account")]
    fn usage_merge_refuses_a_name_it_cannot_read(from: &str) {
        assert!(Cli::try_parse_from(["caudra", "usage", "merge", from, "anthropic"]).is_err());
    }

    #[test_case("2026-06-01", Some("2026-06-01T00:00:00Z"); "a_date_at_midnight_utc")]
    #[test_case("2026-06-01T12:30:00+02:00", Some("2026-06-01T10:30:00Z"); "an_rfc_3339_time")]
    #[test_case("2026-06-01T12:30:00", None; "a_time_without_an_offset")]
    #[test_case("June 1st", None; "words")]
    fn usage_merge_reads_its_cutoff(before: &str, expected: Option<&str>) {
        let parsed = Cli::try_parse_from([
            "caudra",
            "usage",
            "merge",
            "anthropic",
            "anthropic:work",
            "--before",
            before,
        ]);
        let Some(expected) = expected else {
            assert!(parsed.is_err());
            return;
        };
        let Some(Command::Usage {
            action: UsageAction::Merge { before, .. },
        }) = parsed.unwrap().command
        else {
            panic!("{USAGE_MERGE_NOT_PARSED}");
        };
        assert_eq!(
            before.map(|before| before.to_string()).as_deref(),
            Some(expected)
        );
    }

    #[test]
    fn prompt_flag_parses() {
        let cli = Cli::try_parse_from(["caudra", "--prompt", "hello"]).unwrap();

        assert_eq!(cli.prompt.as_deref(), Some("hello"));
        assert!(!cli.print);
    }

    #[test]
    fn prompt_accepts_leading_hyphen() {
        let cli = Cli::try_parse_from(["caudra", "--prompt", "-v is broken"]).unwrap();

        assert_eq!(cli.prompt.as_deref(), Some("-v is broken"));
    }

    #[test_case(NODE_ID, NODE_ID ; "node_id")]
    #[test_case(LEGACY_NODE_ID, LEGACY_NODE_AS_NODE_ID ; "legacy_node_id_with_a_leading_hyphen")]
    fn attach_takes_a_node_id_in_either_form(node: &str, attached: &str) {
        let address = format!("{node}/{ATTACHED_SESSION}");
        let cli = Cli::try_parse_from(["caudra", "--attach", &address]).unwrap();

        assert_eq!(
            cli.attach
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            [format!("{attached}/{ATTACHED_SESSION}")]
        );
    }

    #[test]
    fn print_short_flag_still_means_print() {
        let cli = Cli::try_parse_from(["caudra", "-p", "--prompt", "x"]).unwrap();

        assert!(cli.print);
        assert_eq!(cli.prompt.as_deref(), Some("x"));
    }

    #[test_case("fix the bug"; "quoted_sentence")]
    #[test_case("mdoels"; "mistyped_subcommand")]
    fn rejects_bare_positional(arg: &str) {
        let kind = Cli::try_parse_from(["caudra", arg]).err().map(|e| e.kind());

        assert_eq!(kind, Some(clap::error::ErrorKind::InvalidSubcommand));
    }

    #[test]
    fn rejects_positional_after_subcommand() {
        assert!(Cli::try_parse_from(["caudra", "models", "extra"]).is_err());
    }

    #[test]
    fn ephemeral_flag_parses() {
        let cli = Cli::try_parse_from(["caudra", "--ephemeral"]).unwrap();

        assert!(cli.ephemeral);
    }

    #[test]
    fn provider_auth_method_parses() {
        let cli = Cli::try_parse_from(["caudra", "auth", "login", "openai", "--method", "api-key"])
            .unwrap();

        assert!(matches!(
            cli.command,
            Some(Command::Auth {
                action: AuthAction::Login {
                    provider: Some(provider),
                    method: Some(AuthMethod::ApiKey),
                    hostname: None,
                    name: None,
                    decision: false,
                    image: false,
                    embedding: false,
                }
            }) if provider == "openai"
        ));
    }

    #[test_case(&["caudra", "auth", "login", "--decision"], None; "menu")]
    #[test_case(&["caudra", "auth", "login", "--decision", "openai"], Some("openai"); "preset")]
    #[test_case(&["caudra", "auth", "login", "custom", "--decision"], Some("custom"); "custom")]
    fn decision_login_parses(args: &[&str], expected: Option<&str>) {
        let cli = Cli::try_parse_from(args).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Auth {
                action: AuthAction::Login { provider, decision: true, .. }
            }) if provider.as_deref() == expected
        ));
    }

    #[test_case(&["caudra", "auth", "login", "openai", "--decision", "--method", "api-key"]; "method")]
    #[test_case(&["caudra", "auth", "login", "openai", "--decision", "--hostname", "company.ghe.com"]; "hostname")]
    fn decision_login_rejects_provider_flags(args: &[&str]) {
        assert_eq!(
            Cli::try_parse_from(args).err().map(|error| error.kind()),
            Some(ErrorKind::ArgumentConflict)
        );
    }

    #[test]
    fn decision_logout_parses() {
        let cli =
            Cli::try_parse_from(["caudra", "auth", "logout", "--decision", "tunnel"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Auth {
                action: AuthAction::Logout { provider, name: None, all: false, decision: true, image: false, embedding: false }
            }) if provider == "tunnel"
        ));
    }

    #[test_case(&["caudra", "auth", "login", "--image"], None; "menu")]
    #[test_case(&["caudra", "auth", "login", "--image", "bfl"], Some("bfl"); "named")]
    fn image_login_parses(args: &[&str], expected: Option<&str>) {
        let cli = Cli::try_parse_from(args).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Auth {
                action: AuthAction::Login { provider, image: true, decision: false, .. }
            }) if provider.as_deref() == expected
        ));
    }

    #[test]
    fn image_logout_parses() {
        let cli = Cli::try_parse_from(["caudra", "auth", "logout", "--image", "fal"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Auth {
                action: AuthAction::Logout { provider, name: None, all: false, decision: false, image: true, embedding: false }
            }) if provider == "fal"
        ));
    }

    #[test_case(&["caudra", "auth", "logout", "anthropic", "work"], Some(WORK_PROVIDER_ACCOUNT), false; "named")]
    #[test_case(&["caudra", "auth", "logout", "anthropic", "--all"], None, true; "every_provider_account")]
    #[test_case(&["caudra", "auth", "logout", "anthropic"], None, false; "the_only_one")]
    fn provider_account_logout_parses(args: &[&str], name: Option<&str>, every: bool) {
        let cli = Cli::try_parse_from(args).unwrap();
        let Some(Command::Auth {
            action:
                AuthAction::Logout {
                    provider,
                    name: parsed,
                    all,
                    decision: false,
                    image: false,
                    embedding: false,
                },
        }) = cli.command
        else {
            panic!("{PROVIDER_ACCOUNT_LOGOUT_NOT_PARSED}");
        };
        assert_eq!(provider, "anthropic");
        assert_eq!(parsed.as_ref().map(ProviderAccountName::as_str), name);
        assert_eq!(all, every);
    }

    #[test_case(&["caudra", "auth", "logout", "anthropic", "work", "--all"]; "name_and_all")]
    #[test_case(&["caudra", "auth", "logout", "tunnel", "work", "--decision"]; "name_and_decision")]
    #[test_case(&["caudra", "auth", "login", "--decision", "openai", "--name", "work"]; "login_name_and_decision")]
    #[test_case(&["caudra", "auth", "login", "--image", "--decision"]; "login_image_and_decision")]
    #[test_case(&["caudra", "auth", "login", "--image", "openai", "--method", "api-key"]; "login_image_and_method")]
    #[test_case(&["caudra", "auth", "logout", "fal", "work", "--image"]; "logout_name_and_image")]
    #[test_case(&["caudra", "auth", "login", "--embedding", "--decision"]; "login_embedding_and_decision")]
    #[test_case(&["caudra", "auth", "login", "--embedding", "--image"]; "login_embedding_and_image")]
    #[test_case(&["caudra", "auth", "login", "openai", "--embedding", "--method", "api-key"]; "login_embedding_and_method")]
    #[test_case(&["caudra", "auth", "logout", "jina", "work", "--embedding"]; "logout_name_and_embedding")]
    #[test_case(&["caudra", "auth", "logout", "jina", "--embedding", "--decision"]; "logout_embedding_and_decision")]
    fn provider_account_flags_conflict(args: &[&str]) {
        assert_eq!(
            Cli::try_parse_from(args).err().map(|error| error.kind()),
            Some(ErrorKind::ArgumentConflict)
        );
    }

    #[test_case("auto", ProviderAccountSelection::Auto; "auto")]
    #[test_case(WORK_PROVIDER_ACCOUNT, ProviderAccountSelection::Pinned(ProviderAccountName::new(WORK_PROVIDER_ACCOUNT).unwrap()); "pinned")]
    fn auth_use_parses(provider_account: &str, expected: ProviderAccountSelection) {
        let cli =
            Cli::try_parse_from(["caudra", "auth", "use", "anthropic", provider_account]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Auth { action: AuthAction::Use { provider_account: parsed, .. } }) if parsed == expected
        ));
    }

    #[test]
    fn an_invalid_provider_account_name_is_refused() {
        assert_eq!(
            Cli::try_parse_from(["caudra", "auth", "rename", "anthropic", "work", "no/slash"])
                .err()
                .map(|error| error.kind()),
            Some(ErrorKind::ValueValidation)
        );
    }

    #[test_case("tunnel"; "endpoint")]
    #[test_case("off"; "off")]
    fn decisions_use_parses(name: &str) {
        let cli = Cli::try_parse_from(["caudra", "decisions", "use", name]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Decisions { action: DecisionAction::Use { name: parsed } }) if parsed == name
        ));
    }

    #[test_case(&["caudra", "auth", "login", "--embedding"], None; "menu")]
    #[test_case(&["caudra", "auth", "login", "--embedding", "ollama"], Some("ollama"); "preset")]
    fn embedding_login_parses(args: &[&str], expected: Option<&str>) {
        let cli = Cli::try_parse_from(args).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Auth {
                action: AuthAction::Login { provider, embedding: true, decision: false, image: false, .. }
            }) if provider.as_deref() == expected
        ));
    }

    #[test]
    fn embedding_logout_parses() {
        let cli = Cli::try_parse_from(["caudra", "auth", "logout", "--embedding", "jina"]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Auth {
                action: AuthAction::Logout { provider, embedding: true, decision: false, image: false, .. }
            }) if provider == "jina"
        ));
    }

    #[test_case(&["caudra", "embeddings", "test"], None; "active")]
    #[test_case(&["caudra", "embeddings", "test", "jina"], Some("jina"); "named")]
    fn embeddings_test_parses(args: &[&str], expected: Option<&str>) {
        let cli = Cli::try_parse_from(args).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Embeddings { action: EmbeddingAction::Test { name } }) if name.as_deref() == expected
        ));
    }

    #[test_case(&["caudra", "decisions", "test"], None; "active")]
    #[test_case(&["caudra", "decisions", "test", "tunnel"], Some("tunnel"); "named")]
    fn decisions_test_parses(args: &[&str], expected: Option<&str>) {
        let cli = Cli::try_parse_from(args).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Decisions { action: DecisionAction::Test { name } }) if name.as_deref() == expected
        ));
    }

    #[test_case("decisions"; "decision")]
    #[test_case("embeddings"; "embedding")]
    fn endpoint_rename_parses(class: &str) {
        const FROM: &str = "tunnel";
        const TO: &str = "laptop";
        let cli = Cli::try_parse_from(["caudra", class, "rename", FROM, TO]).unwrap();
        assert!(matches!(
            cli.command,
            Some(Command::Decisions { action: DecisionAction::Rename { from, to } })
                | Some(Command::Embeddings { action: EmbeddingAction::Rename { from, to } })
                if from == FROM && to == TO
        ));
    }

    #[test]
    fn copilot_enterprise_hostname_parses() {
        let cli = Cli::try_parse_from([
            "caudra",
            "auth",
            "login",
            "copilot-enterprise",
            "--method",
            "import",
            "--hostname",
            "company.ghe.com",
        ])
        .unwrap();

        assert!(matches!(
            cli.command,
            Some(Command::Auth {
                action: AuthAction::Login {
                    method: Some(AuthMethod::Import),
                    hostname: Some(hostname),
                    ..
                }
            }) if hostname == "company.ghe.com"
        ));
    }

    #[test]
    fn hostname_requires_provider() {
        assert!(
            Cli::try_parse_from(["caudra", "auth", "login", "--hostname", "company.ghe.com"])
                .is_err()
        );
    }

    #[test]
    fn provider_auth_method_requires_provider() {
        assert!(Cli::try_parse_from(["caudra", "auth", "login", "--method", "oauth"]).is_err());
    }

    #[test_case(&["caudra", "agents", "create", "--alias", AGENT_ALIAS, "--cwd", AGENT_CWD], Some(AGENT_CWD), None ; "create_cwd")]
    #[test_case(&["caudra", "agents", "create", "--alias", AGENT_ALIAS, "--cwd", AGENT_CWD, "--profile", AGENT_PROFILE], Some(AGENT_CWD), Some(AGENT_PROFILE) ; "create_profile")]
    #[test_case(&["caudra", "agents", "edit", AGENT_ALIAS, "--cwd", AGENT_CWD], Some(AGENT_CWD), None ; "edit_cwd")]
    #[test_case(&["caudra", "agents", "edit", AGENT_ALIAS, "--profile", AGENT_PROFILE], None, Some(AGENT_PROFILE) ; "edit_profile")]
    fn agent_create_and_edit_take_a_directory_and_profile(
        args: &[&str],
        cwd: Option<&str>,
        profile: Option<&str>,
    ) {
        let cli = Cli::try_parse_from(args).unwrap();
        let (parsed_cwd, definition) = match cli.command {
            Some(Command::Agents {
                action:
                    AgentAction::Create {
                        cwd, definition, ..
                    },
            }) => (Some(cwd), definition),
            Some(Command::Agents {
                action:
                    AgentAction::Edit {
                        cwd, definition, ..
                    },
            }) => (cwd, definition),
            _ => panic!("{AGENT_NOT_PARSED}"),
        };
        assert_eq!(parsed_cwd.as_deref(), cwd);
        assert_eq!(definition.profile.as_deref(), profile);
    }

    /// A subcommand arg that takes a global arg's id overrides it, and clap
    /// copies its value up to the global one. That is only right when both
    /// are the same flag.
    #[test]
    fn subcommand_args_never_take_the_id_of_another_global_flag() {
        fn clashes(
            command: &ClapCommand,
            globals: &[(String, Option<String>)],
            clashing: &mut Vec<String>,
        ) {
            for subcommand in command.get_subcommands() {
                for arg in subcommand
                    .get_arguments()
                    .filter(|arg| !arg.is_global_set())
                {
                    if globals.iter().any(|(id, long)| {
                        id == arg.get_id().as_str() && long.as_deref() != arg.get_long()
                    }) {
                        clashing.push(format!("{} {}", subcommand.get_name(), arg.get_id()));
                    }
                }
                clashes(subcommand, globals, clashing);
            }
        }
        let mut root = Cli::command();
        root.build();
        let globals: Vec<_> = root
            .get_arguments()
            .filter(|arg| arg.is_global_set())
            .map(|arg| (arg.get_id().to_string(), arg.get_long().map(str::to_owned)))
            .collect();
        let mut clashing = Vec::new();
        clashes(&root, &globals, &mut clashing);
        assert!(clashing.is_empty(), "{clashing:?}");
    }
}
