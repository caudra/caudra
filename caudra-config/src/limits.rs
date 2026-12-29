//! What a chain of limits allows. Every level must allow an item, so adding a
//! level can only ever take something away, and a refusal names the first
//! level that refused.

use std::collections::BTreeSet;
use std::fmt;
use std::mem;
use std::sync::Arc;

use globset::{Glob, GlobBuilder, GlobSet};
use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use url::{Host, Url};

use caudra_storage::hub_managed::strip_hub_prefix;
use caudra_storage::id::SpaceId;
use caudra_storage::spaces::ALL_SPACES;
use caudra_storage::spaces::limits::{BLOCKED, BlockedCall, Budget, ItemSet, Limits, LimitsError};
use caudra_storage::thinking::effort_rank;

use crate::{
    CODE_HOSTED_TOOLS, Effect, PermissionRule, ToolKey, ToolKeyParseError, is_builtin_tool,
};

/// Tools that only carry other calls or show what a call already returned.
/// Each carried call is checked on its own, so blocking the carrier would
/// protect nothing and take away what the limits allow.
pub const CARRIER_TOOLS: [&str; 3] = ["batch", "code", "tool_output"];

/// What follows a tool's name in the names below it: `computer` is above
/// `computer:exec`, and `mcp:github` above `mcp:github.list_issues`.
const BELOW_A_TOOL: [char; 2] = [':', '.'];

/// Starts the name of an MCP server's tool, `mcp:github.list_issues`.
pub const MCP_TOOL_PREFIX: &str = "mcp:";
/// The modules of `code` whose tools carry the name of their server or app.
const NAME_THEIR_SERVER: [&str; 2] = ["apps", "mcp"];

/// The tool that runs commands on this machine.
const SHELL: &str = "shell";
/// The modules of `code` that start programs on this machine, which an agent
/// that writes files can replace.
const STARTS_PROGRAMS: [&str; 2] = ["host", "pstack"];

/// What may follow a model's name and still run that model: a release, Caudra's
/// long context window and a gateway's variant, in this order.
const ANY_RELEASE: &str = "{,-latest,-[0-9][0-9][0-9][0-9],-20[0-9][0-9][0-9][0-9][0-9][0-9],-20[0-9][0-9]-[0-9][0-9]-[0-9][0-9]}";
const ANY_CONTEXT: &str = "{,-1m}";
const ANY_VARIANT: &str = "{,:*}";
/// The release a provider moves on by itself.
const LATEST: &str = "-latest";
const LONG_CONTEXT: &str = "-1m";
/// How many digits a release without its year or its day has.
const SHORT_STAMP: usize = 4;

/// What an edit of a space calls the document of its limits.
const LIMITS: &str = "limits";

/// Which kind of model a spec is asked for as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelUse {
    Chat,
    Decision,
    Embedding,
    Image,
}

/// Lists every name that the provider of the model `spec` takes for it.
/// `caudra-providers` knows them.
pub struct ModelAliases(pub fn(spec: &str) -> Vec<String>);

inventory::collect!(ModelAliases);

/// A part of the limits that names items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitPart {
    Tool,
    Website,
    Model(ModelUse),
    ProviderAccount,
    Profile,
    Skill,
    McpServer,
    Connection,
    /// A repository or project of any connection.
    Repository,
}

impl LimitPart {
    pub const ALL: [Self; 12] = [
        Self::Tool,
        Self::Website,
        Self::Model(ModelUse::Chat),
        Self::Model(ModelUse::Decision),
        Self::Model(ModelUse::Embedding),
        Self::Model(ModelUse::Image),
        Self::ProviderAccount,
        Self::Profile,
        Self::Skill,
        Self::McpServer,
        Self::Connection,
        Self::Repository,
    ];

    /// Its name in a document of limits, such as `tools` or `models.chat`.
    pub const fn path(self) -> &'static str {
        match self {
            Self::Tool => "tools",
            Self::Website => "websites",
            Self::Model(ModelUse::Chat) => "models.chat",
            Self::Model(ModelUse::Decision) => "models.decisions",
            Self::Model(ModelUse::Embedding) => "models.embeddings",
            Self::Model(ModelUse::Image) => "models.images",
            Self::ProviderAccount => "provider_accounts",
            Self::Profile => "profiles",
            Self::Skill => "skills",
            Self::McpServer => "mcp_servers",
            Self::Connection => "connections",
            Self::Repository => "repositories",
        }
    }

    pub fn from_path(path: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|part| part.path() == path)
    }

    fn set(self, limits: &Limits) -> Option<&ItemSet> {
        limits
            .sets()
            .find_map(|(path, set)| (path == self.path()).then_some(set))
    }

    fn set_mut(self, limits: &mut Limits) -> &mut Option<ItemSet> {
        match self {
            Self::Tool => &mut limits.tools,
            Self::Website => &mut limits.websites,
            Self::Model(ModelUse::Chat) => &mut limits.models.chat,
            Self::Model(ModelUse::Decision) => &mut limits.models.decisions,
            Self::Model(ModelUse::Embedding) => &mut limits.models.embeddings,
            Self::Model(ModelUse::Image) => &mut limits.models.images,
            Self::ProviderAccount => &mut limits.provider_accounts,
            Self::Profile => &mut limits.profiles,
            Self::Skill => &mut limits.skills,
            Self::McpServer => &mut limits.mcp_servers,
            Self::Connection => &mut limits.connections,
            Self::Repository => &mut limits.repositories,
        }
    }

    const fn noun(self) -> &'static str {
        match self {
            Self::Tool => "tool",
            Self::Website => "website",
            Self::Model(_) => "model",
            Self::ProviderAccount => "provider account",
            Self::Profile => "prompt profile",
            Self::Skill => "skill",
            Self::McpServer => "MCP server",
            Self::Connection => "connection",
            Self::Repository => "repository",
        }
    }
}

/// Whose limits a level holds, written as the start of a sentence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LevelOwner {
    Space {
        id: SpaceId,
        name: String,
    },
    /// A subagent that was given limits of its own.
    Task(String),
    /// A persistent agent whose definition has limits.
    Agent(String),
}

impl fmt::Display for LevelOwner {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Space { id, .. } if *id == ALL_SPACES => {
                formatter.write_str("The baseline of all spaces")
            }
            Self::Space { name, .. } => write!(formatter, "The space \"{name}\""),
            Self::Task(name) => write!(formatter, "The task \"{name}\""),
            Self::Agent(name) => write!(formatter, "The agent \"{name}\""),
        }
    }
}

/// An item a level of the chain does not allow. Its sentence stays on one
/// line, because the agent wrote the item.
#[derive(Debug, Clone, PartialEq, Eq, Error, Serialize, Deserialize)]
#[error("{by} blocks the {} {}", .part.noun(), .item.replace(char::is_control, " "))]
pub struct Blocked {
    pub part: LimitPart,
    pub item: String,
    pub by: LevelOwner,
    /// Whether the call would pass if `by` allowed read-only commands.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reads: bool,
}

/// Why an agent may not do what it asked for.
#[derive(Debug, Clone, PartialEq, Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "refusal")]
pub enum Refusal {
    #[error(transparent)]
    Blocked(#[from] Blocked),
    #[error("{by} blocks {call}")]
    BlockedCall { call: BlockedCall, by: LevelOwner },
    #[error("{by} allows only commands that read")]
    NotReadOnly { by: LevelOwner },
    #[error("{by} lets agents change files only in the projects of their space")]
    OutsideProjects { by: LevelOwner },
    #[error("{by} does not allow every {}, and this call does not say which one it uses", .part.noun())]
    Unnamed { part: LimitPart, by: LevelOwner },
    #[error("{by} is paused")]
    Paused { by: LevelOwner },
    #[error("{by} has spent its budget of {budget}; it starts over on {next} (UTC)")]
    Spent {
        by: LevelOwner,
        budget: Budget,
        /// The UTC date the next period starts on.
        next: Date,
    },
    #[error(
        "{by} has a budget in dollars, and the price of {model} is unknown; use a model with a known price, or set the budget in tokens"
    )]
    Unpriced { by: LevelOwner, model: String },
    #[error("this session's space no longer exists")]
    Gone,
    #[error("the limits of this session's space could not be read: {error}")]
    Unreadable { error: String },
}

impl Refusal {
    pub(crate) fn unreadable(error: impl fmt::Display) -> Self {
        Self::Unreadable {
            error: error.to_string(),
        }
    }

    /// Whether the same work is let through once the space is resumed or the
    /// budget starts over, so it waits instead of failing.
    pub fn is_temporary(&self) -> bool {
        matches!(self, Self::Paused { .. } | Self::Spent { .. })
    }
}

#[derive(Debug, Error)]
pub enum LevelError {
    #[error(transparent)]
    Limits(#[from] LimitsError),
    #[error("invalid pattern in limits: {error}")]
    Pattern {
        part: LimitPart,
        #[source]
        error: globset::Error,
    },
    #[error("limits block calls of no tool: {0}")]
    BlockedTool(#[from] ToolKeyParseError),
    #[error(
        "limits name a website by its host alone, such as example.com, which covers everything below it, not {0:?}"
    )]
    Website(String),
    #[error("{}", still_allowed(.item, .entries))]
    StillAllowed {
        part: LimitPart,
        item: String,
        /// The entries that allow more than `item`.
        entries: Vec<String>,
    },
}

fn still_allowed(item: &str, entries: &[String]) -> String {
    let named = entries.join(", ");
    match entries.len() {
        1 => format!("the entry {named} still allows {item}. Change that entry in the limits"),
        _ => format!("the entries {named} still allow {item}. Change those entries in the limits"),
    }
}

impl LevelError {
    /// Where in an edit of a space the mistake is, such as `limits.tools`.
    pub fn field(&self) -> String {
        let part = match self {
            Self::Limits(error) => error.part(),
            Self::Pattern { part, .. } | Self::StillAllowed { part, .. } => Some(part.path()),
            Self::BlockedTool(_) => Some(BLOCKED),
            Self::Website(_) => Some(LimitPart::Website.path()),
        };
        part.map_or_else(|| LIMITS.into(), |part| format!("{LIMITS}.{part}"))
    }
}

/// What the limits of a space block and the user wants allowed again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Allowance {
    Item {
        part: LimitPart,
        item: String,
    },
    Call(BlockedCall),
    /// The shell, for commands that read.
    ReadOnlyCommands,
}

/// `limits` with `what` allowed, and the entries that had to go for it. An
/// entry with a pattern goes as a whole. Limits that allow it already stay as
/// they are. For commands that read, the entry of the shell itself is not
/// among those that had to go, because the shell stays limited.
pub fn allow(limits: &Limits, what: &Allowance) -> Result<(Limits, Vec<String>), LevelError> {
    let mut limits = limits.clone();
    let mut removed = Vec::new();
    match what {
        Allowance::Call(call) => {
            let gone = limits.blocked.extract_if(.., |blocked| blocked == call);
            removed.extend(gone.map(|call| call.to_string()));
        }
        Allowance::ReadOnlyCommands => {
            let level = Level::new(LevelOwner::Task(String::new()), limits.clone())?;
            if !level.allows(LimitPart::Tool, SHELL, None) {
                let shell = Allowance::Item {
                    part: LimitPart::Tool,
                    item: SHELL.to_owned(),
                };
                (limits, removed) = allow(&limits, &shell)?;
                removed.retain(|entry| entry != SHELL);
                limits.read_only_commands = true;
            }
        }
        Allowance::Item { part, item } => {
            let set = part.set_mut(&mut limits);
            match set {
                None => {}
                Some(ItemSet::Only(items)) => {
                    if !Matcher::new(*part, true, items)?.matches(item) {
                        items.insert(literal(*part, item));
                    }
                }
                Some(ItemSet::Except(items)) => {
                    let names = known_names(*part, item);
                    for entry in mem::take(items) {
                        let named = Matcher::new(*part, false, &[entry.clone()].into())?;
                        if names.iter().any(|name| named.matches(name)) {
                            removed.push(entry);
                        } else {
                            items.insert(entry);
                        }
                    }
                    if items.is_empty() {
                        *set = None;
                    }
                }
            }
        }
    }
    Ok((limits, removed))
}

/// `limits` with `item` blocked, and what is below it. A list of the only ones
/// loses the entries for them, and every other list gains one. An entry that
/// allows any of it along with something else stays, so the error names it.
/// Limits that block `item` already stay as they are.
pub fn block(limits: &Limits, part: LimitPart, item: &str) -> Result<Limits, LevelError> {
    let mut limits = limits.clone();
    let entry = literal(part, item);
    let set = part.set_mut(&mut limits);
    match set.get_or_insert_with(|| ItemSet::Except(BTreeSet::new())) {
        ItemSet::Only(items) => {
            let has_tools = part == LimitPart::Tool && has_tools_below(item);
            let mut entries = Vec::new();
            for known in mem::take(items) {
                if known == entry || covers(part, false, &entry, &known)? {
                    continue;
                }
                if covers(part, true, &known, item)? || has_tools && reaches_below(&known, item) {
                    entries.push(known.clone());
                }
                items.insert(known);
            }
            if !entries.is_empty() {
                return Err(LevelError::StillAllowed {
                    part,
                    item: item.to_owned(),
                    entries,
                });
            }
        }
        ItemSet::Except(items) => {
            if !Matcher::new(part, false, items)?.matches(item) {
                items.insert(entry);
            }
        }
    }
    Ok(limits)
}

/// Whether `entry` covers `item` by itself, on a list of the `only` ones or of
/// the exceptions.
fn covers(part: LimitPart, only: bool, entry: &str, item: &str) -> Result<bool, LevelError> {
    Ok(Matcher::new(part, only, &[entry.to_owned()].into())?.matches(item))
}

/// Whether `item` is a module of `code`, an MCP server or an app. No other tool
/// has tools below it.
fn has_tools_below(item: &str) -> bool {
    match item.split_once(':') {
        Some((module, name)) => NAME_THEIR_SERVER.contains(&module) && !name.contains('.'),
        None => !is_builtin_tool(item) || CODE_HOSTED_TOOLS.contains(&item),
    }
}

/// Whether the pattern `entry` matches some tool below `item`. It does if some
/// beginning of it, with its braces closed, matches the start of the names there,
/// because the rest of a pattern always matches something.
fn reaches_below(entry: &str, item: &str) -> bool {
    let ends = entry.char_indices().map(|(end, _)| end);
    let mut beginnings = ends.chain([entry.len()]).map(|end| &entry[..end]);
    beginnings.any(|beginning| {
        (0..=beginning.matches('{').count()).any(|open| {
            let closed = format!("{beginning}{}", "}".repeat(open));
            glob(LimitPart::Tool, &closed).is_ok_and(|glob| {
                let glob = glob.compile_matcher();
                BELOW_A_TOOL
                    .iter()
                    .any(|below| glob.is_match(format!("{item}{below}")))
            })
        })
    })
}

/// The entry that names `item`, whatever characters a pattern reads otherwise.
fn literal(part: LimitPart, item: &str) -> String {
    match part {
        LimitPart::Website => host(item).unwrap_or_else(|| item.to_owned()),
        _ => globset::escape(item),
    }
}

/// `item` and, for a model, the other names its provider takes for it.
fn known_names(part: LimitPart, item: &str) -> Vec<String> {
    let mut names = vec![item.to_owned()];
    if let LimitPart::Model(_) = part {
        let aliases = inventory::iter::<ModelAliases>();
        names.extend(aliases.flat_map(|aliases| (aliases.0)(item)));
    }
    names
}

/// The fewest entries that name `tools`: one that is below another needs none
/// of its own.
pub fn tool_entries(tools: &BTreeSet<&str>) -> BTreeSet<String> {
    let is_below = |tool: &str| {
        let mut ends = tool.match_indices(BELOW_A_TOOL).map(|(end, _)| end);
        ends.any(|end| tools.contains(&tool[..end]))
    };
    tools
        .iter()
        .filter(|tool| !is_below(tool))
        .map(|tool| literal(LimitPart::Tool, tool))
        .collect()
}

/// Whether `tool` is a module that starts programs on this machine, or a call
/// of one.
fn starts_programs(tool: &str) -> bool {
    let module = tool.split(BELOW_A_TOOL).next().unwrap_or(tool);
    STARTS_PROGRAMS.contains(&module)
}

#[derive(Debug)]
enum Matcher {
    /// Names or patterns of them. A tool's name also covers those below it, and
    /// a blocked model's every other name that runs the same model.
    Names(GlobSet),
    /// Names or patterns of them. One in the hub's library also goes by the name
    /// it has there.
    Library(GlobSet),
    /// Hosts, each with everything below it.
    Hosts(BTreeSet<String>),
}

impl Matcher {
    fn new(part: LimitPart, only: bool, items: &BTreeSet<String>) -> Result<Self, LevelError> {
        if part == LimitPart::Website {
            let hosts = items.iter().map(|item| {
                host(item)
                    .filter(|host| !host.contains('*'))
                    .ok_or_else(|| LevelError::Website(item.clone()))
            });
            return Ok(Self::Hosts(hosts.collect::<Result<_, _>>()?));
        }
        let mut names = GlobSet::builder();
        for item in items {
            names.add(glob(part, item)?);
            if part == LimitPart::Tool {
                for below in BELOW_A_TOOL {
                    names.add(glob(part, &format!("{item}{below}*"))?);
                }
            }
            if matches!(part, LimitPart::Model(_)) && !only {
                names.add(glob(part, &names_of_model(&item.to_lowercase()))?);
            }
        }
        let names = names
            .build()
            .map_err(|error| LevelError::Pattern { part, error })?;
        Ok(match part {
            LimitPart::Skill | LimitPart::Profile => Self::Library(names),
            _ => Self::Names(names),
        })
    }

    fn matches(&self, item: &str) -> bool {
        match self {
            Self::Names(names) => names.is_match(item),
            Self::Library(names) => {
                let shared = strip_hub_prefix(item);
                names.is_match(item) || shared.is_some_and(|name| names.is_match(name))
            }
            Self::Hosts(hosts) => host(item).is_some_and(|host| {
                hosts.iter().any(|known| {
                    host.strip_suffix(known.as_str())
                        .is_some_and(|above| above.is_empty() || above.ends_with('.'))
                })
            }),
        }
    }
}

/// The pattern `name` among the items of `part`.
fn glob(part: LimitPart, name: &str) -> Result<Glob, LevelError> {
    let ignores_case = matches!(part, LimitPart::Model(_) | LimitPart::Repository);
    GlobBuilder::new(name)
        .case_insensitive(ignores_case)
        .empty_alternates(true)
        .build()
        .map_err(|error| LevelError::Pattern { part, error })
}

/// The pattern of every name that may run the model `entry` names. An entry with
/// a date leaves out the other dates, but not the names without one, because
/// the provider may run that release for them.
fn names_of_model(entry: &str) -> String {
    let alternates = entry.rfind(['}', ']']).map_or(0, |last| last + 1);
    let variant = entry[alternates..].find(':');
    let (model, variant) = match variant.map(|start| entry.split_at(alternates + start)) {
        Some(named) => named,
        None => (entry, ANY_VARIANT),
    };
    let (model, context) = match model.strip_suffix(LONG_CONTEXT) {
        Some(model) => (model, LONG_CONTEXT),
        None => (model, ANY_CONTEXT),
    };
    let mut ends = model.match_indices('-').map(|(end, _)| end);
    let release = ends.find(|&end| end >= alternates && is_release(&model[end..]));
    let (model, release) = model.split_at(release.unwrap_or(model.len()));
    let releases = match release {
        "" | LATEST => ANY_RELEASE.to_owned(),
        dated => format!("{{,{LATEST},{dated}}}"),
    };
    format!("{model}{releases}{context}{variant}")
}

/// Whether `end`, the end of a model's name from a dash on, says which release
/// it is.
fn is_release(end: &str) -> bool {
    let stamp = &end[1..];
    let is_short = stamp.len() == SHORT_STAMP && stamp.bytes().all(|byte| byte.is_ascii_digit());
    end == LATEST || is_short || stamp.parse::<Date>().is_ok()
}

/// `name` as hosts are compared: the way a URL spells it, without the root's dot.
fn host(name: &str) -> Option<String> {
    let host = Host::parse(name.trim_end_matches('.')).ok()?;
    Some(host.to_string())
}

#[derive(Debug)]
struct PartSet {
    part: LimitPart,
    only: bool,
    items: Matcher,
}

/// One level of a chain, ready to answer.
#[derive(Debug)]
pub struct Level {
    owner: LevelOwner,
    limits: Limits,
    sets: Vec<PartSet>,
    /// The permission rule for each of the limits' blocked calls.
    denials: Vec<PermissionRule>,
}

impl Level {
    pub fn new(owner: LevelOwner, limits: Limits) -> Result<Self, LevelError> {
        limits.validate()?;
        let sets = LimitPart::ALL
            .into_iter()
            .filter_map(|part| part.set(&limits).map(|set| (part, set)))
            .map(|(part, set)| {
                let only = matches!(set, ItemSet::Only(_));
                Ok(PartSet {
                    part,
                    only,
                    items: Matcher::new(part, only, set.items())?,
                })
            })
            .collect::<Result<_, LevelError>>()?;
        let denials = limits
            .blocked
            .iter()
            .map(|call| {
                Ok(PermissionRule {
                    tool: ToolKey::parse(&call.tool)?,
                    scope: Some(call.scope.clone()),
                    effect: Effect::Deny,
                })
            })
            .collect::<Result<_, ToolKeyParseError>>()?;
        Ok(Self {
            owner,
            limits,
            sets,
            denials,
        })
    }

    /// Refuses `limits` that no agent could be held to, so they are never saved.
    pub fn check(limits: &Limits) -> Result<(), LevelError> {
        Self::new(LevelOwner::Task(String::new()), limits.clone()).map(|_| ())
    }

    pub fn owner(&self) -> &LevelOwner {
        &self.owner
    }

    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    fn set(&self, part: LimitPart) -> Option<&PartSet> {
        self.sets.iter().find(|set| set.part == part)
    }

    fn allows(&self, part: LimitPart, item: &str, alias: Option<&str>) -> bool {
        self.set(part).is_none_or(|set| {
            let named = |name: &str| set.items.matches(name);
            (named(item) || alias.is_some_and(named)) == set.only
        })
    }

    fn blocks_by_name(&self, part: LimitPart, item: &str) -> bool {
        self.set(part)
            .is_some_and(|set| !set.only && set.items.matches(item))
    }
}

/// The levels that hold for one agent, the outermost first.
#[derive(Debug, Clone, Default)]
pub struct EffectiveLimits {
    levels: Vec<Arc<Level>>,
}

impl EffectiveLimits {
    pub fn new(levels: Vec<Arc<Level>>) -> Self {
        Self { levels }
    }

    pub fn levels(&self) -> &[Arc<Level>] {
        &self.levels
    }

    /// Whether no level limits anything.
    pub fn is_empty(&self) -> bool {
        self.levels.iter().all(|level| level.limits.is_empty())
    }

    /// Whether any level limits `part`, so a caller with nothing to filter
    /// can skip the work.
    pub fn limits_part(&self, part: LimitPart) -> bool {
        self.levels.iter().any(|level| level.set(part).is_some())
    }

    /// Whether every level allows `item`. An MCP server's tool also needs its
    /// server. A module that starts programs is blocked where the shell is, and
    /// a level that lists what it allows has to list the module itself.
    pub fn check(&self, part: LimitPart, item: &str) -> Result<(), Blocked> {
        if let LimitPart::Model(_) = part {
            return self.check_model(part, item);
        }
        if part == LimitPart::Tool {
            if CARRIER_TOOLS.contains(&item) {
                return Ok(());
            }
            let mcp_tool = item.strip_prefix(MCP_TOOL_PREFIX);
            if let Some((server, _)) = mcp_tool.and_then(|tool| tool.split_once('.')) {
                self.check(LimitPart::McpServer, server)?;
            }
        }
        self.check_either(part, item, None)?;
        let blocks_shell = |level: &&Arc<Level>| level.blocks_by_name(LimitPart::Tool, SHELL);
        match self.levels.iter().find(blocks_shell) {
            Some(level) if part == LimitPart::Tool && starts_programs(item) => Err(Blocked {
                part,
                item: SHELL.to_owned(),
                by: level.owner.clone(),
                reads: false,
            }),
            _ => Ok(()),
        }
    }

    /// [`Self::check`], and that no module starts programs under a level that
    /// allows only commands that read.
    pub fn check_use(&self, part: LimitPart, item: &str) -> Result<(), Refusal> {
        self.check(part, item)?;
        match self.read_only_commands() {
            Some(by) if part == LimitPart::Tool && starts_programs(item) => {
                Err(Refusal::NotReadOnly { by: by.clone() })
            }
            _ => Ok(()),
        }
    }

    /// Whether every level allows `item`, which a level may also know as
    /// `alias`. A refusal names `item`, unless the level blocks it as `alias`.
    pub fn check_either(
        &self,
        part: LimitPart,
        item: &str,
        alias: Option<&str>,
    ) -> Result<(), Blocked> {
        let refuses = |level: &&Arc<Level>| !level.allows(part, item, alias);
        match self.levels.iter().find(refuses) {
            None => Ok(()),
            Some(level) => {
                let alias = alias.filter(|_| level.allows(part, item, None));
                Err(Blocked {
                    part,
                    item: alias.unwrap_or(item).to_owned(),
                    by: level.owner.clone(),
                    reads: false,
                })
            }
        }
    }

    /// Whether every level allows the model `spec`. A blocked model stays
    /// blocked by the other names its provider takes for it, and a refusal then
    /// says the blocked one. A list of the only models allows just what it names.
    fn check_model(&self, part: LimitPart, spec: &str) -> Result<(), Blocked> {
        if !self.limits_part(part) {
            return Ok(());
        }
        let names = known_names(part, spec);
        let refused = self.levels.iter().find_map(|level| {
            let item: &str = match level.allows(part, spec, None) {
                false => spec,
                true => names.iter().find(|name| level.blocks_by_name(part, name))?,
            };
            Some(Blocked {
                part,
                item: item.to_owned(),
                by: level.owner.clone(),
                reads: false,
            })
        });
        refused.map_or(Ok(()), Err)
    }

    /// Whether a single level blocks `item`, so that allowing it there is
    /// enough.
    pub fn blocked_once(&self, part: LimitPart, item: &str) -> bool {
        let blocks = |level: &&Arc<Level>| !level.allows(part, item, None);
        self.levels.iter().filter(blocks).count() == 1
    }

    /// Refuses a call that may use any item of `part`, once a level limits
    /// them.
    pub fn check_unnamed(&self, part: LimitPart) -> Result<(), Refusal> {
        match self.levels.iter().find(|level| level.set(part).is_some()) {
            None => Ok(()),
            Some(level) => Err(Refusal::Unnamed {
                part,
                by: level.owner.clone(),
            }),
        }
    }

    /// Whether every level allows the website of `url`.
    pub fn check_url(&self, url: &Url) -> Result<(), Blocked> {
        url.host_str()
            .map_or(Ok(()), |host| self.check(LimitPart::Website, host))
    }

    pub fn allows(&self, part: LimitPart, item: &str) -> bool {
        self.check_use(part, item).is_ok()
    }

    /// The items of `part` that a list of the only ones names in full, so not
    /// by a pattern.
    pub fn named(&self, part: LimitPart) -> impl Iterator<Item = &str> {
        self.levels
            .iter()
            .filter_map(move |level| match part.set(&level.limits) {
                Some(ItemSet::Only(items)) => Some(items),
                _ => None,
            })
            .flatten()
            .map(String::as_str)
            .filter(|item| globset::escape(item) == *item)
    }

    /// The websites the levels allow alone, `None` when no level names any,
    /// and the ones they block. Each stands for everything below it too.
    pub fn websites(&self) -> (Option<BTreeSet<&str>>, BTreeSet<&str>) {
        let mut allowed: Option<BTreeSet<&str>> = None;
        let mut blocked = BTreeSet::new();
        let sets = self
            .levels
            .iter()
            .filter_map(|level| level.set(LimitPart::Website));
        for set in sets {
            if let Matcher::Hosts(hosts) = &set.items {
                let named = hosts.iter().map(String::as_str);
                match set.only {
                    true => allowed.get_or_insert_default().extend(named),
                    false => blocked.extend(named),
                }
            }
        }
        if let Some(allowed) = &mut allowed {
            allowed.retain(|host| self.allows(LimitPart::Website, host));
        }
        (allowed, blocked)
    }

    /// The calls the levels refuse: which level does, and the permission rule
    /// that finds such a call.
    pub fn blocked_calls(
        &self,
    ) -> impl Iterator<Item = (&LevelOwner, &BlockedCall, &PermissionRule)> {
        self.levels.iter().flat_map(|level| {
            let calls = level.limits.blocked.iter().zip(&level.denials);
            calls.map(|(call, denial)| (&level.owner, call, denial))
        })
    }

    /// The first level that allows only commands that read, `None` when every
    /// command may run.
    pub fn read_only_commands(&self) -> Option<&LevelOwner> {
        let level = |level: &&Arc<Level>| level.limits.read_only_commands;
        self.levels.iter().find(level).map(|level| &level.owner)
    }

    /// The first level that lets tools change files only in the projects of the
    /// space, `None` when they may change them anywhere.
    pub fn changes_only_in_projects(&self) -> Option<&LevelOwner> {
        let level = |level: &&Arc<Level>| level.limits.changes_only_in_projects;
        self.levels.iter().find(level).map(|level| &level.owner)
    }

    /// The highest effort every level allows, `None` without a maximum.
    pub fn max_effort(&self) -> Option<&str> {
        self.levels
            .iter()
            .filter_map(|level| level.limits.effort.as_deref())
            .min_by_key(|effort| effort_rank(effort))
    }

    pub fn budgets(&self) -> impl Iterator<Item = (&LevelOwner, &Budget)> {
        self.levels.iter().filter_map(|level| {
            level
                .limits
                .budget
                .as_ref()
                .map(|budget| (&level.owner, budget))
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, from_value, json};
    use test_case::test_case;

    use super::*;

    const OUTER: &str = "outer";
    const INNER: &str = "inner";
    const MODEL: &str = "lab/vast";
    const OTHER_NAME: &str = "lab/flagship";

    inventory::submit!(ModelAliases(names_of));

    fn names_of(spec: &str) -> Vec<String> {
        match spec {
            MODEL | OTHER_NAME => [MODEL, OTHER_NAME].map(str::to_owned).into(),
            _ => Vec::new(),
        }
    }

    fn chain(outer: &str, inner: &str) -> EffectiveLimits {
        EffectiveLimits::new(
            [(OUTER, outer), (INNER, inner)]
                .map(|(name, limits)| {
                    let owner = LevelOwner::Task(name.into());
                    Arc::new(Level::new(owner, serde_json::from_str(limits).unwrap()).unwrap())
                })
                .into(),
        )
    }

    #[test_case(r#"{"tools":{"only":["read","shell"]}}"#, r#"{"tools":{"only":["read","webfetch"]}}"#, "read", None; "both_allow")]
    #[test_case(r#"{"tools":{"only":["read"]}}"#, r#"{"tools":{"only":["read","shell"]}}"#, "shell", Some(OUTER); "inner_never_widens")]
    #[test_case(r#"{"tools":{"except":["browser"]}}"#, r#"{"tools":{"except":["shell"]}}"#, "shell", Some(INNER); "inner_tightens")]
    #[test_case(r#"{"tools":{"only":[]}}"#, "{}", "read", Some(OUTER); "only_nothing_blocks_everything")]
    #[test_case(r#"{"tools":{"only":[]}}"#, "{}", "code", None; "a_carrier_stays")]
    #[test_case(r#"{"tools":{"only":["mcp:github.*"]}}"#, "{}", "mcp:github.list_issues", None; "a_pattern_covers_a_server")]
    #[test_case(r#"{"tools":{"only":["mcp:github.*"]}}"#, "{}", "mcp:jira.list_issues", Some(OUTER); "a_pattern_stops_at_its_server")]
    #[test_case(r#"{"tools":{"except":["computer"]}}"#, "{}", "computer:exec", Some(OUTER); "a_module_covers_its_calls")]
    #[test_case(r#"{"tools":{"except":["mcp:github"]}}"#, "{}", "mcp:github.list_issues", Some(OUTER); "a_server_covers_its_tools")]
    #[test_case(r#"{"tools":{"except":["mcp:git"]}}"#, "{}", "mcp:github.list_issues", None; "a_name_is_no_prefix")]
    #[test_case("{}", r#"{"tools":{"except":["shell"]}}"#, "host:environment", Some(INNER); "a_module_that_starts_programs_goes_with_the_shell")]
    #[test_case("{}", r#"{"tools":{"except":["shell"]}}"#, "docs:convert", None; "any_other_module_stays")]
    #[test_case(r#"{"tools":{"only":["host"]}}"#, "{}", "host:environment", None; "a_listed_module_needs_no_shell")]
    #[test_case(r#"{"tools":{"only":["shell"]}}"#, "{}", "host:environment", Some(OUTER); "a_listed_shell_brings_no_module")]
    fn a_tool_needs_every_level(outer: &str, inner: &str, tool: &str, refused_by: Option<&str>) {
        let refused = chain(outer, inner).check(LimitPart::Tool, tool).err();
        assert_eq!(
            refused.map(|blocked| blocked.by),
            refused_by.map(|name| LevelOwner::Task(name.into()))
        );
    }

    const READ_ONLY: &str = r#"{"read_only_commands":true}"#;

    #[test_case(READ_ONLY, READ_ONLY => Some(LevelOwner::Task(OUTER.into())); "both")]
    #[test_case(READ_ONLY, "{}" => Some(LevelOwner::Task(OUTER.into())); "the_outer_one")]
    #[test_case("{}", READ_ONLY => Some(LevelOwner::Task(INNER.into())); "the_inner_one")]
    #[test_case(READ_ONLY, r#"{"read_only_commands":false}"# => Some(LevelOwner::Task(OUTER.into())); "an_inner_one_never_widens")]
    #[test_case("{}", "{}" => None; "none")]
    fn one_level_keeps_commands_to_reading(outer: &str, inner: &str) -> Option<LevelOwner> {
        chain(outer, inner).read_only_commands().cloned()
    }

    const IN_PROJECTS: &str = r#"{"changes_only_in_projects":true}"#;

    #[test_case(IN_PROJECTS, IN_PROJECTS => Some(LevelOwner::Task(OUTER.into())); "both")]
    #[test_case(IN_PROJECTS, "{}" => Some(LevelOwner::Task(OUTER.into())); "the_outer_one")]
    #[test_case("{}", IN_PROJECTS => Some(LevelOwner::Task(INNER.into())); "the_inner_one")]
    #[test_case(IN_PROJECTS, r#"{"changes_only_in_projects":false}"# => Some(LevelOwner::Task(OUTER.into())); "an_inner_one_never_widens")]
    #[test_case(READ_ONLY, READ_ONLY => None; "none")]
    fn one_level_keeps_changes_in_projects(outer: &str, inner: &str) -> Option<LevelOwner> {
        chain(outer, inner).changes_only_in_projects().cloned()
    }

    #[test_case("host:environment", false; "a_module_that_starts_programs")]
    #[test_case("pstack:orch", false; "one_that_is_listed")]
    #[test_case(SHELL, true; "the_shell")]
    #[test_case("docs:convert", true; "any_other_module")]
    fn no_module_starts_programs_where_commands_only_read(tool: &str, allowed: bool) {
        let limits = chain(
            READ_ONLY,
            r#"{"tools":{"only":["docs","host","pstack","shell"]}}"#,
        );
        limits.check(LimitPart::Tool, tool).unwrap();
        let refused = Refusal::NotReadOnly {
            by: LevelOwner::Task(OUTER.into()),
        };
        assert_eq!(
            limits.check_use(LimitPart::Tool, tool),
            if allowed { Ok(()) } else { Err(refused) }
        );
        assert_eq!(limits.allows(LimitPart::Tool, tool), allowed);
    }

    #[test_case(r#"{"tools":{"except":["shell"]}}"#, SHELL; "with_the_shell")]
    #[test_case(r#"{"tools":{"except":["pstack","shell"]}}"#, "pstack:orch"; "by_its_own_name")]
    fn a_refusal_names_what_to_allow_first(limits: &str, item: &str) {
        let refused = chain(limits, "{}").check(LimitPart::Tool, "pstack:orch");
        assert_eq!(refused.unwrap_err().item, item);
    }

    #[test_case("github.com", true; "itself")]
    #[test_case("API.GitHub.com.", true; "below_it_in_any_spelling")]
    #[test_case("notgithub.com", false; "a_longer_name")]
    #[test_case("github.com.evil.test", false; "a_name_that_starts_with_it")]
    fn a_website_covers_its_subdomains(host: &str, allowed: bool) {
        let limits = chain(r#"{"websites":{"only":["github.com"]}}"#, "{}");
        assert_eq!(limits.allows(LimitPart::Website, host), allowed);
    }

    #[test_case("caudra/caudra", true; "one_of_its_owner")]
    #[test_case("Caudra/Secret", false; "a_blocked_one_in_any_spelling")]
    #[test_case("caudra-labs/caudra", false; "one_of_another_owner")]
    fn a_repository_needs_every_level(repository: &str, allowed: bool) {
        let limits = chain(
            r#"{"repositories":{"only":["caudra/*"]}}"#,
            r#"{"repositories":{"except":["caudra/secret"]}}"#,
        );
        assert_eq!(limits.allows(LimitPart::Repository, repository), allowed);
    }

    #[test]
    fn a_call_names_what_it_uses_only_where_that_is_limited() {
        let limits = chain("{}", r#"{"repositories":{"except":["caudra/secret"]}}"#);
        limits.check_unnamed(LimitPart::Connection).unwrap();
        assert_eq!(
            limits.check_unnamed(LimitPart::Repository),
            Err(Refusal::Unnamed {
                part: LimitPart::Repository,
                by: LevelOwner::Task(INNER.into()),
            })
        );
    }

    #[test]
    fn all_except_nothing_is_no_limit() {
        let limits = chain("{}", r#"{"repositories":{"except":[]}}"#);
        limits.check_unnamed(LimitPart::Repository).unwrap();
        assert!(!limits.limits_part(LimitPart::Repository));
    }

    #[test_case("mcp:github.list_issues", false; "its_tool")]
    #[test_case("mcp:jira.list_issues", true; "a_tool_of_another_server")]
    #[test_case("mcp:read_resource", true; "a_helper")]
    fn a_blocked_server_takes_its_tools_with_it(tool: &str, allowed: bool) {
        let limits = chain("{}", r#"{"mcp_servers":{"except":["github"]}}"#);
        assert_eq!(limits.allows(LimitPart::Tool, tool), allowed);
        assert!(!limits.allows(LimitPart::McpServer, "github"));
    }

    #[test_case("https://bücher.example/buy", "bücher.example"; "in_its_own_script")]
    #[test_case("http://[::1]:8080/", "[::1]"; "an_address")]
    #[test_case("http://0x7f.1/", "127.0.0.1"; "an_address_spelled_otherwise")]
    fn a_url_is_held_to_its_website(url: &str, website: &str) {
        let limits = chain(
            &json!({"websites": {"except": [website]}}).to_string(),
            "{}",
        );
        limits.check_url(&Url::parse(url).unwrap()).unwrap_err();
    }

    #[test_case(json!({"websites": {"only": ["https://github.com"]}}), "limits.websites"; "a_url")]
    #[test_case(json!({"websites": {"only": ["github.com/caudra"]}}), "limits.websites"; "a_page")]
    #[test_case(json!({"websites": {"except": ["*.github.com"]}}), "limits.websites"; "a_pattern_of_hosts")]
    #[test_case(json!({"blocked": [{"tool": "mcp:github", "scope": "*"}]}), "limits.blocked"; "a_blocked_tool_that_does_not_exist")]
    #[test_case(json!({"blocked": [{"tool": "shell", "scope": ""}]}), "limits.blocked"; "a_blocked_call_of_nothing")]
    #[test_case(json!({"tools": {"only": ["[shell"]}}), "limits.tools"; "a_broken_pattern")]
    #[test_case(json!({"models": {"chat": {"except": ["lab/{a"]}}}), "limits.models.chat"; "a_broken_pattern_of_models")]
    #[test_case(json!({"skills": {"only": [" "]}}), "limits.skills"; "a_blank_name")]
    #[test_case(json!({"effort": "huge"}), "limits.effort"; "an_unknown_effort")]
    #[test_case(json!({"budget": {"per": "day"}}), "limits.budget"; "an_empty_budget")]
    #[test_case(json!({"skills": {"only": ["s".repeat(1 << 20)]}}), "limits"; "too_much_of_all")]
    fn a_bad_entry_names_its_part(limits: Value, field: &str) {
        let error = Level::check(&from_value(limits).unwrap()).unwrap_err();
        assert_eq!(error.field(), field);
    }

    #[test]
    fn part_names_match_the_document() {
        for part in LimitPart::ALL {
            let path = part.path();
            let set = json!({"only": [path]});
            let document = path.rsplit('.').fold(set, |inner, key| json!({key: inner}));
            let mut limits: Limits = from_value(document).unwrap();
            let mut expected = Some(ItemSet::Only([path.to_owned()].into()));
            assert_eq!(part.set(&limits), expected.as_ref());
            assert_eq!(part.set_mut(&mut limits), &mut expected);
            assert_eq!(LimitPart::from_path(path), Some(part));
        }
        assert_eq!(LimitPart::from_path(BLOCKED), None);
    }

    fn item(part: LimitPart, item: &str) -> Allowance {
        Allowance::Item {
            part,
            item: item.into(),
        }
    }

    #[test_case(
        json!({"tools": {"only": ["file_read"]}, "skills": {"only": []}}),
        item(LimitPart::Tool, "shell"),
        json!({"tools": {"only": ["file_read", "shell"]}, "skills": {"only": []}}), &[];
        "joins_the_only_ones"
    )]
    #[test_case(
        json!({"mcp_servers": {"only": []}}),
        item(LimitPart::McpServer, "lab*"),
        json!({"mcp_servers": {"only": ["lab[*]"]}}), &[];
        "a_name_that_reads_as_a_pattern"
    )]
    #[test_case(
        json!({"websites": {"only": []}}),
        item(LimitPart::Website, "API.GitHub.com."),
        json!({"websites": {"only": ["api.github.com"]}}), &[];
        "a_website"
    )]
    #[test_case(
        json!({"tools": {"except": ["browser:*", "shell"]}, "effort": "low"}),
        item(LimitPart::Tool, "browser:open"),
        json!({"tools": {"except": ["shell"]}, "effort": "low"}), &["browser:*"];
        "takes_a_whole_pattern_out"
    )]
    #[test_case(
        json!({"models": {"chat": {"except": ["lab/*"]}, "images": {"except": ["lab/*"]}}}),
        item(LimitPart::Model(ModelUse::Chat), "lab/large"),
        json!({"models": {"images": {"except": ["lab/*"]}}}), &["lab/*"];
        "takes_the_last_exception_out"
    )]
    #[test_case(
        json!({"models": {"chat": {"except": ["lab/small", MODEL]}}}),
        item(LimitPart::Model(ModelUse::Chat), OTHER_NAME),
        json!({"models": {"chat": {"except": ["lab/small"]}}}), &[MODEL];
        "a_model_by_its_providers_other_name"
    )]
    #[test_case(
        json!({"skills": {"except": ["deploy", "review"]}}),
        item(LimitPart::Skill, "hub:deploy"),
        json!({"skills": {"except": ["review"]}}), &["deploy"];
        "a_skill_of_the_hubs_library_by_its_name_there"
    )]
    #[test_case(
        json!({"tools": {"only": ["browser"]}}),
        item(LimitPart::Tool, "browser:open"),
        json!({"tools": {"only": ["browser"]}}), &[];
        "allowed_already"
    )]
    #[test_case(
        json!({"blocked": [{"tool": "shell", "scope": "git push *"}, {"tool": "shell", "scope": "rm *"}]}),
        Allowance::Call(BlockedCall { tool: "shell".into(), scope: "git push *".into() }),
        json!({"blocked": [{"tool": "shell", "scope": "rm *"}]}), &["shell git push *"];
        "a_blocked_call"
    )]
    #[test_case(
        json!({"tools": {"except": ["browser:*", "shell"]}, "effort": "low"}),
        Allowance::ReadOnlyCommands,
        json!({"tools": {"except": ["browser:*"]}, "read_only_commands": true, "effort": "low"}), &[];
        "commands_that_read"
    )]
    #[test_case(
        json!({"tools": {"except": ["s*"]}}),
        Allowance::ReadOnlyCommands,
        json!({"read_only_commands": true}), &["s*"];
        "commands_that_read_out_of_a_pattern"
    )]
    #[test_case(
        json!({"tools": {"only": ["file_read"]}}),
        Allowance::ReadOnlyCommands,
        json!({"tools": {"only": ["file_read", "shell"]}, "read_only_commands": true}), &[];
        "commands_that_read_beside_the_only_tools"
    )]
    #[test_case(
        json!({"tools": {"except": ["shell"]}, "blocked": [{"tool": "shell", "scope": "git log *"}]}),
        Allowance::ReadOnlyCommands,
        json!({"read_only_commands": true, "blocked": [{"tool": "shell", "scope": "git log *"}]}), &[];
        "commands_that_read_but_no_blocked_call"
    )]
    #[test_case(
        json!({"tools": {"except": []}}),
        Allowance::ReadOnlyCommands,
        json!({"tools": {"except": []}}), &[];
        "commands_that_read_where_every_command_runs"
    )]
    fn allowing_an_item_changes_only_its_part(
        before: Value,
        what: Allowance,
        after: Value,
        gone: &[&str],
    ) {
        let (limits, removed) = allow(&from_value(before).unwrap(), &what).unwrap();
        assert_eq!(serde_json::to_value(&limits).unwrap(), after);
        assert_eq!(removed, gone);
        if let Allowance::Item { part, item } = what {
            assert!(chain(&after.to_string(), "{}").allows(part, &item));
        }
    }

    #[test_case("{}", false; "by_the_inner_one")]
    #[test_case(r#"{"tools": {"except": ["shell"]}}"#, true; "by_the_outer_one")]
    fn one_allowance_is_enough_where_one_level_blocks(outer: &str, blocked: bool) {
        let once = |inner: &str| chain(outer, inner).blocked_once(LimitPart::Tool, SHELL);
        assert_eq!(once("{}"), blocked);
        assert_eq!(once(r#"{"tools": {"only": ["file_read"]}}"#), !blocked);
    }

    #[test_case(
        json!({"skills": {"only": []}}),
        LimitPart::Tool, "shell",
        json!({"tools": {"except": ["shell"]}, "skills": {"only": []}});
        "starts_a_list"
    )]
    #[test_case(
        json!({"tools": {"except": ["browser"]}}),
        LimitPart::Tool, "lab*",
        json!({"tools": {"except": ["browser", "lab[*]"]}});
        "joins_the_exceptions"
    )]
    #[test_case(
        json!({"tools": {"except": ["computer"]}}),
        LimitPart::Tool, "computer:exec",
        json!({"tools": {"except": ["computer"]}});
        "below_an_exception_already"
    )]
    #[test_case(
        json!({"tools": {"only": ["file_read", "lab[*]"]}}),
        LimitPart::Tool, "lab*",
        json!({"tools": {"only": ["file_read"]}});
        "leaves_the_only_ones"
    )]
    #[test_case(
        json!({"websites": {"only": ["API.GitHub.com", "GitHub.com", "docs.rs"]}}),
        LimitPart::Website, "github.com",
        json!({"websites": {"only": ["docs.rs"]}});
        "takes_along_what_is_below_it"
    )]
    #[test_case(
        json!({"models": {"chat": {"only": ["lab/large", "lab/large-1m", "lab/large-mini"]}}}),
        LimitPart::Model(ModelUse::Chat), "lab/large",
        json!({"models": {"chat": {"only": ["lab/large-mini"]}}});
        "takes_along_every_name_of_a_model"
    )]
    #[test_case(
        json!({"tools": {"only": ["file_read"]}}),
        LimitPart::Tool, "shell",
        json!({"tools": {"only": ["file_read"]}});
        "never_among_the_only_ones"
    )]
    fn blocking_an_item_keeps_the_other_entries(
        before: Value,
        part: LimitPart,
        item: &str,
        after: Value,
    ) {
        let limits = block(&from_value(before).unwrap(), part, item).unwrap();
        assert_eq!(serde_json::to_value(&limits).unwrap(), after);
        assert!(!chain(&after.to_string(), "{}").allows(part, item));
    }

    #[test_case(
        &["computer"],
        "the entry computer still allows computer:exec. Change that entry in the limits";
        "alone"
    )]
    #[test_case(
        &["comp*", "computer"],
        "the entries comp*, computer still allow computer:exec. Change those entries in the limits";
        "among_others"
    )]
    fn a_broader_entry_is_named(broader: &[&str], says: &str) {
        let only = [broader, &["computer:exec", "shell"]].concat();
        let limits = from_value(json!({"tools": {"only": only}})).unwrap();
        let error = block(&limits, LimitPart::Tool, "computer:exec").unwrap_err();
        assert_eq!(error.field(), "limits.tools");
        assert_eq!(error.to_string(), says);
    }

    #[test]
    fn an_entry_for_the_hubs_library_is_named() {
        let limits = from_value(json!({"skills": {"only": ["deploy", "hub:deploy"]}})).unwrap();
        match block(&limits, LimitPart::Skill, "hub:deploy") {
            Err(LevelError::StillAllowed { entries, .. }) => assert_eq!(entries, ["deploy"]),
            blocked => panic!("deploy still allows it, got {blocked:?}"),
        }
    }

    #[test_case("*:exec", "computer", true; "a_call_of_any_module")]
    #[test_case("mcp:*.list_issues", "mcp:github", true; "a_tool_of_any_server")]
    #[test_case("{shell,computer:exec}", "computer", true; "one_of_several")]
    #[test_case("{shell,browser}:exec", "computer", false; "a_call_of_other_modules")]
    #[test_case("mcp:jira.*", "mcp:github", false; "the_tools_of_another_server")]
    #[test_case("[ab]*", "computer", false; "names_that_start_otherwise")]
    #[test_case("apps:*.run", "apps:builds", true; "a_tool_of_any_app")]
    #[test_case("mcp:*.get_*", "mcp:jira.create_issue", false; "nothing_is_below_a_tool_of_a_server")]
    #[test_case("*:get", "history:search", false; "nor_below_a_call_of_a_module")]
    #[test_case("*_read", "shell", false; "nor_below_a_tool_that_is_no_module")]
    fn a_pattern_that_reaches_below_the_item_is_named(pattern: &str, item: &str, reaches: bool) {
        let limits = from_value(json!({"tools": {"only": [pattern]}})).unwrap();
        match block(&limits, LimitPart::Tool, item) {
            Err(LevelError::StillAllowed { entries, .. }) if reaches => {
                assert_eq!(entries, [pattern]);
            }
            blocked => {
                assert!(!reaches, "{blocked:?}");
                assert_eq!(blocked.unwrap(), limits);
            }
        }
    }

    #[test]
    fn a_tool_below_another_needs_no_entry() {
        let tools = [
            "history",
            "history:search",
            "lab*",
            "mcp:github",
            "mcp:github.list_issues",
            "mcp:jira.list_issues",
            "shell",
            "shellcheck",
        ];
        let entries = tool_entries(&tools.into());
        assert_eq!(
            entries.iter().collect::<Vec<_>>(),
            [
                "history",
                "lab[*]",
                "mcp:github",
                "mcp:jira.list_issues",
                "shell",
                "shellcheck",
            ]
        );
        let limits = chain(&json!({"tools": {"only": entries}}).to_string(), "{}");
        assert!(
            tools
                .iter()
                .all(|tool| limits.allows(LimitPart::Tool, tool))
        );
    }

    #[test]
    fn each_level_may_know_an_account_by_either_name() {
        let limits = chain(
            r#"{"provider_accounts":{"only":["anthropic:work"]}}"#,
            r#"{"provider_accounts":{"only":["anthropic:work-hub"]}}"#,
        );
        limits
            .check_either(
                LimitPart::ProviderAccount,
                "anthropic:work",
                Some("anthropic:work-hub"),
            )
            .unwrap();
    }

    #[test_case("skills", LimitPart::Skill; "skill")]
    #[test_case("profiles", LimitPart::Profile; "profile")]
    fn a_name_covers_the_copy_of_the_hubs_library(field: &str, part: LimitPart) {
        let named = |kind: &str| chain(&json!({field: {kind: ["review"]}}).to_string(), "{}");
        let allowed = |limits: &EffectiveLimits| {
            ["review", "hub:review", "hub:deploy"].map(|item| limits.allows(part, item))
        };
        assert_eq!(allowed(&named("only")), [true, true, false]);
        assert_eq!(allowed(&named("except")), [false, false, true]);
    }

    #[test_case("work", "work"; "its_first_name")]
    #[test_case("work-hub", "work-hub"; "its_other_name")]
    #[test_case("*", "work"; "both")]
    fn a_refusal_names_what_allow_can_take_back(blocked: &str, named: &str) {
        let part = LimitPart::ProviderAccount;
        let limits = json!({"provider_accounts": {"except": [blocked]}});
        let refused = chain(&limits.to_string(), "{}").check_either(part, "work", Some("work-hub"));
        let item = refused.unwrap_err().item;
        assert_eq!(item, named);
        let what = Allowance::Item { part, item };
        let (limits, _) = allow(&from_value(limits).unwrap(), &what).unwrap();
        assert!(limits.is_empty());
    }

    #[test]
    fn a_kind_of_model_is_limited_on_its_own() {
        let limits = chain(r#"{"models":{"chat":{"only":["anthropic/*"]}}}"#, "{}");
        let spec = "openai/gpt-6.1-sol";
        assert!(!limits.allows(LimitPart::Model(ModelUse::Chat), spec));
        assert!(limits.allows(LimitPart::Model(ModelUse::Image), spec));
    }

    #[test_case("lab/large", "lab/large-1m", true; "with_a_long_context")]
    #[test_case("lab/large", "lab/large-20251101", true; "one_release")]
    #[test_case("lab/large", "lab/large-2025-11-01-1m", true; "one_release_with_a_long_context")]
    #[test_case("lab/large", "lab/large-2511", true; "one_release_by_its_month")]
    #[test_case("lab/large", "lab/large-latest", true; "the_newest_release")]
    #[test_case("lab/large", "lab/large:nitro", true; "a_gateways_variant")]
    #[test_case("lab/large", "Lab/Large", true; "in_another_case")]
    #[test_case("lab/large-20251101", "lab/large", true; "a_release_without_its_date")]
    #[test_case("lab/large-2025-11-01", "lab/large-1m", true; "a_release_without_its_date_and_with_a_long_context")]
    #[test_case("lab/large-2511", "lab/large-latest", true; "a_release_that_may_be_the_newest")]
    #[test_case("lab/large-20251101-1m", "lab/large-1m", true; "a_long_context_without_its_date")]
    #[test_case("lab/large-1m", "lab/large-20251101-1m", true; "a_long_context_with_a_date")]
    #[test_case("Lab/Large-Latest", "lab/large-2511", true; "a_release_the_newest_may_be")]
    #[test_case("lab/{large:free,small}", "lab/small-2511", true; "one_of_several")]
    #[test_case("lab/large", "lab/large-mini", false; "another_model")]
    #[test_case("lab/large-test", "lab/large", false; "a_model_whose_name_ends_like_latest")]
    #[test_case("lab/large-", "lab/large", false; "a_model_whose_name_ends_in_a_dash")]
    #[test_case("lab/large-1m", "lab/large", false; "with_the_usual_context")]
    #[test_case("lab/large-20251101", "lab/large-20260101", false; "another_release")]
    #[test_case("lab/large:free", "lab/large:nitro", false; "another_variant")]
    fn a_blocked_model_stays_blocked_by_any_name(entry: &str, spec: &str, blocked: bool) {
        let limits = json!({"models": {"chat": {"except": [entry]}}});
        let limits = chain(&limits.to_string(), "{}");
        assert_eq!(
            limits.allows(LimitPart::Model(ModelUse::Chat), spec),
            !blocked
        );
    }

    #[test_case("Lab/Large", true; "in_another_case")]
    #[test_case("lab/large-20251101", false; "one_release")]
    #[test_case("lab/large-1m", false; "with_a_long_context")]
    #[test_case("lab/large:online", false; "a_gateways_variant")]
    fn an_allowed_model_allows_no_other_name(spec: &str, allowed: bool) {
        let limits = chain(r#"{"models":{"chat":{"only":["lab/large"]}}}"#, "{}");
        assert_eq!(
            limits.allows(LimitPart::Model(ModelUse::Chat), spec),
            allowed
        );
    }

    #[test]
    fn a_blocked_model_stays_blocked_by_its_providers_other_name() {
        let part = LimitPart::Model(ModelUse::Chat);
        let limits = |kind: &str| {
            let limits = json!({"models": {"chat": {kind: [MODEL]}}});
            chain(&limits.to_string(), "{}")
        };
        let refused = limits("except").check(part, OTHER_NAME).unwrap_err();
        assert_eq!(refused.item, MODEL);
        assert!(!limits("only").allows(part, OTHER_NAME));
    }

    #[test]
    fn the_lowest_maximum_effort_wins() {
        assert_eq!(
            chain(r#"{"effort":"medium"}"#, r#"{"effort":"max"}"#).max_effort(),
            Some("medium")
        );
        assert_eq!(chain("{}", "{}").max_effort(), None);
    }

    #[test]
    fn only_a_pause_and_a_spent_budget_pass_by_themselves() {
        let by = || LevelOwner::Task(OUTER.into());
        let part = LimitPart::Model(ModelUse::Chat);
        let temporary = [
            Refusal::Paused { by: by() },
            Refusal::Spent {
                by: by(),
                budget: from_value(json!({"tokens": 10, "per": "day"})).unwrap(),
                next: Date::constant(2026, 12, 25),
            },
        ];
        let lasting = [
            Refusal::Blocked(Blocked {
                part,
                item: String::new(),
                by: by(),
                reads: false,
            }),
            Refusal::NotReadOnly { by: by() },
            Refusal::OutsideProjects { by: by() },
            Refusal::Unnamed { part, by: by() },
            Refusal::Unpriced {
                by: by(),
                model: String::new(),
            },
            Refusal::Gone,
            Refusal::unreadable(""),
        ];
        assert!(temporary.iter().all(Refusal::is_temporary));
        assert!(!lasting.iter().any(Refusal::is_temporary));
    }

    #[test_case("shell", "shell" ; "as_it_is")]
    #[test_case("shell\nTo allow it", "shell To allow it" ; "on_one_line")]
    fn a_refusal_names_the_item_and_the_level(item: &str, named: &str) {
        let by = LevelOwner::Space {
            id: SpaceId::generate(),
            name: "Release".into(),
        };
        let blocked = Blocked {
            part: LimitPart::Tool,
            item: item.into(),
            by,
            reads: false,
        };
        assert_eq!(
            blocked.to_string(),
            format!("The space \"Release\" blocks the tool {named}")
        );
    }
}
