//! What a chain of limits allows. Every level must allow an item, so adding a
//! level can only ever take something away, and a refusal names the first
//! level that refused.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;

use globset::{GlobBuilder, GlobSet};
use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use url::{Host, Url};

use caudra_storage::id::SpaceId;
use caudra_storage::spaces::ALL_SPACES;
use caudra_storage::spaces::limits::{BLOCKED, BlockedCall, Budget, ItemSet, Limits, LimitsError};
use caudra_storage::thinking::effort_rank;

use crate::{Effect, PermissionRule, ToolKey, ToolKeyParseError};

/// Tools that only carry other calls or show what a call already returned.
/// Each carried call is checked on its own, so blocking the carrier would
/// protect nothing and take away what the limits allow.
pub const CARRIER_TOOLS: [&str; 3] = ["batch", "code", "tool_output"];

/// What follows a tool's name in the names below it: `computer` is above
/// `computer:exec`, and `mcp:github` above `mcp:github.list_issues`.
const BELOW_A_TOOL: [char; 2] = [':', '.'];

/// Starts the name of an MCP server's tool, `mcp:github.list_issues`.
pub const MCP_TOOL_PREFIX: &str = "mcp:";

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
}

/// Why an agent may not do what it asked for.
#[derive(Debug, Clone, PartialEq, Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "refusal")]
pub enum Refusal {
    #[error(transparent)]
    Blocked(#[from] Blocked),
    #[error("{by} blocks {call}")]
    BlockedCall { call: BlockedCall, by: LevelOwner },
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
    Item { part: LimitPart, item: String },
    Call(BlockedCall),
}

/// `limits` with `what` allowed, and the entries that had to go for it. An
/// entry with a pattern goes as a whole. Limits that allow it already stay as
/// they are.
pub fn allow(limits: &Limits, what: &Allowance) -> Result<(Limits, Vec<String>), LevelError> {
    let mut limits = limits.clone();
    let mut removed = Vec::new();
    match what {
        Allowance::Call(call) => {
            let gone = limits.blocked.extract_if(.., |blocked| blocked == call);
            removed.extend(gone.map(|call| call.to_string()));
        }
        Allowance::Item { part, item } => {
            let set = part.set_mut(&mut limits);
            match set {
                None => {}
                Some(ItemSet::Only(items)) => {
                    if !Matcher::new(*part, items)?.matches(item) {
                        items.insert(literal(*part, item));
                    }
                }
                Some(ItemSet::Except(items)) => {
                    removed = covering(*part, items, item)?;
                    items.retain(|entry| !removed.contains(entry));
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
/// allows more than `item` stays, so the error names it. Limits that block
/// `item` already stay as they are.
pub fn block(limits: &Limits, part: LimitPart, item: &str) -> Result<Limits, LevelError> {
    let mut limits = limits.clone();
    let entry = literal(part, item);
    let set = part.set_mut(&mut limits);
    match set.get_or_insert_with(|| ItemSet::Except(BTreeSet::new())) {
        ItemSet::Only(items) => {
            let named = Matcher::new(part, &[entry.clone()].into())?;
            items.retain(|known| *known != entry && !named.matches(known));
            let entries = covering(part, items, item)?;
            if !entries.is_empty() {
                return Err(LevelError::StillAllowed {
                    part,
                    item: item.to_owned(),
                    entries,
                });
            }
        }
        ItemSet::Except(items) => {
            if !Matcher::new(part, items)?.matches(item) {
                items.insert(entry);
            }
        }
    }
    Ok(limits)
}

/// The entries of `items` that cover `item`.
fn covering(
    part: LimitPart,
    items: &BTreeSet<String>,
    item: &str,
) -> Result<Vec<String>, LevelError> {
    let mut covering = Vec::new();
    for entry in items {
        if Matcher::new(part, &[entry.clone()].into())?.matches(item) {
            covering.push(entry.clone());
        }
    }
    Ok(covering)
}

/// The entry that names `item`, whatever characters a pattern reads otherwise.
fn literal(part: LimitPart, item: &str) -> String {
    match part {
        LimitPart::Website => host(item).unwrap_or_else(|| item.to_owned()),
        _ => globset::escape(item),
    }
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

#[derive(Debug)]
enum Matcher {
    /// Names or patterns of them. A tool's name also covers those below it.
    Names(GlobSet),
    /// Hosts, each with everything below it.
    Hosts(BTreeSet<String>),
}

impl Matcher {
    fn new(part: LimitPart, items: &BTreeSet<String>) -> Result<Self, LevelError> {
        if part == LimitPart::Website {
            let hosts = items.iter().map(|item| {
                host(item)
                    .filter(|host| !host.contains('*'))
                    .ok_or_else(|| LevelError::Website(item.clone()))
            });
            return Ok(Self::Hosts(hosts.collect::<Result<_, _>>()?));
        }
        let invalid = |error| LevelError::Pattern { part, error };
        let glob = |name: &str| {
            GlobBuilder::new(name)
                .case_insensitive(part == LimitPart::Repository)
                .build()
                .map_err(invalid)
        };
        let mut names = GlobSet::builder();
        for item in items {
            names.add(glob(item)?);
            if part == LimitPart::Tool {
                for below in BELOW_A_TOOL {
                    names.add(glob(&format!("{item}{below}*"))?);
                }
            }
        }
        Ok(Self::Names(names.build().map_err(invalid)?))
    }

    fn matches(&self, item: &str) -> bool {
        match self {
            Self::Names(names) => names.is_match(item),
            Self::Hosts(hosts) => host(item).is_some_and(|host| {
                hosts.iter().any(|known| {
                    host.strip_suffix(known.as_str())
                        .is_some_and(|above| above.is_empty() || above.ends_with('.'))
                })
            }),
        }
    }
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
                Ok(PartSet {
                    part,
                    only: matches!(set, ItemSet::Only(_)),
                    items: Matcher::new(part, set.items())?,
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

    /// Whether any level limits `part`, so a caller with nothing to filter
    /// can skip the work.
    pub fn limits_part(&self, part: LimitPart) -> bool {
        self.levels.iter().any(|level| level.set(part).is_some())
    }

    /// Whether every level allows `item`. An MCP server's tool also needs its
    /// server.
    pub fn check(&self, part: LimitPart, item: &str) -> Result<(), Blocked> {
        if part == LimitPart::Tool {
            if CARRIER_TOOLS.contains(&item) {
                return Ok(());
            }
            let mcp_tool = item.strip_prefix(MCP_TOOL_PREFIX);
            if let Some((server, _)) = mcp_tool.and_then(|tool| tool.split_once('.')) {
                self.check(LimitPart::McpServer, server)?;
            }
        }
        self.check_either(part, item, None)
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
                })
            }
        }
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
        self.check(part, item).is_ok()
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
    fn a_tool_needs_every_level(outer: &str, inner: &str, tool: &str, refused_by: Option<&str>) {
        let refused = chain(outer, inner).check(LimitPart::Tool, tool).err();
        assert_eq!(
            refused.map(|blocked| blocked.by),
            refused_by.map(|name| LevelOwner::Task(name.into()))
        );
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
            }),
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
        };
        assert_eq!(
            blocked.to_string(),
            format!("The space \"Release\" blocks the tool {named}")
        );
    }
}
