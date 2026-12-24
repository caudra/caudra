//! What a chain of limits allows. Every level must allow an item, so adding a
//! level can only ever take something away, and a refusal names the first
//! level that refused.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;

use globset::GlobSet;
use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use caudra_storage::id::SpaceId;
use caudra_storage::spaces::ALL_SPACES;
use caudra_storage::spaces::limits::{BlockedCall, Budget, ItemSet, Limits, LimitsError};
use caudra_storage::thinking::effort_rank;

use crate::model_glob;

/// Tools that only carry other calls or show what a call already returned.
/// Each carried call is checked on its own, so blocking the carrier would
/// protect nothing and take away what the limits allow.
pub const CARRIER_TOOLS: [&str; 3] = ["batch", "code", "tool_output"];

/// What follows a tool's name in the names below it: `computer` is above
/// `computer:exec`, and `mcp:github` above `mcp:github.list_issues`.
const BELOW_A_TOOL: [&str; 2] = [":*", ".*"];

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
}

impl LimitPart {
    const ALL: [Self; 11] = [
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
    ];

    fn set(self, limits: &Limits) -> Option<&ItemSet> {
        match self {
            Self::Tool => &limits.tools,
            Self::Website => &limits.websites,
            Self::Model(ModelUse::Chat) => &limits.models.chat,
            Self::Model(ModelUse::Decision) => &limits.models.decisions,
            Self::Model(ModelUse::Embedding) => &limits.models.embeddings,
            Self::Model(ModelUse::Image) => &limits.models.images,
            Self::ProviderAccount => &limits.provider_accounts,
            Self::Profile => &limits.profiles,
            Self::Skill => &limits.skills,
            Self::McpServer => &limits.mcp_servers,
            Self::Connection => &limits.connections,
        }
        .as_ref()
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
    /// A subagent or agent definition that was given limits of its own.
    Task(String),
}

impl fmt::Display for LevelOwner {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Space { id, .. } if *id == ALL_SPACES => {
                formatter.write_str("The baseline of all spaces")
            }
            Self::Space { name, .. } => write!(formatter, "The space \"{name}\""),
            Self::Task(name) => write!(formatter, "The task \"{name}\""),
        }
    }
}

/// An item a level of the chain does not allow.
#[derive(Debug, Clone, PartialEq, Eq, Error, Serialize, Deserialize)]
#[error("{by} blocks the {} {item}", .part.noun())]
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
    #[error("{by} is paused")]
    Paused { by: LevelOwner },
    #[error("{by} has spent its budget of {budget}{}", starts_over(*.next))]
    Spent {
        by: LevelOwner,
        budget: Budget,
        /// The UTC date the next period starts on, for a budget that has one.
        next: Option<Date>,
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
}

fn starts_over(next: Option<Date>) -> String {
    next.map_or_else(String::new, |next| {
        format!("; it starts over on {next} (UTC)")
    })
}

#[derive(Debug, Error)]
pub enum LevelError {
    #[error(transparent)]
    Limits(#[from] LimitsError),
    #[error("invalid pattern in limits: {0}")]
    Pattern(#[from] globset::Error),
}

#[derive(Debug)]
enum Matcher {
    /// Names or patterns of them. A tool's name also covers those below it.
    Names(GlobSet),
    /// Hosts, each with everything below it.
    Hosts(BTreeSet<String>),
}

impl Matcher {
    fn new(part: LimitPart, items: &BTreeSet<String>) -> Result<Self, globset::Error> {
        if part == LimitPart::Website {
            return Ok(Self::Hosts(items.iter().map(|item| host(item)).collect()));
        }
        let mut names = GlobSet::builder();
        for item in items {
            names.add(model_glob(item)?);
            if part == LimitPart::Tool {
                for below in BELOW_A_TOOL {
                    names.add(model_glob(&format!("{item}{below}"))?);
                }
            }
        }
        Ok(Self::Names(names.build()?))
    }

    fn matches(&self, item: &str) -> bool {
        match self {
            Self::Names(names) => names.is_match(item),
            Self::Hosts(hosts) => {
                let host = host(item);
                hosts.iter().any(|known| {
                    host.strip_suffix(known.as_str())
                        .is_some_and(|above| above.is_empty() || above.ends_with('.'))
                })
            }
        }
    }
}

/// `name` as hosts are compared: lower case, without the root's dot.
fn host(name: &str) -> String {
    name.trim_end_matches('.').to_ascii_lowercase()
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
            .collect::<Result<_, globset::Error>>()?;
        Ok(Self {
            owner,
            limits,
            sets,
        })
    }

    pub fn owner(&self) -> &LevelOwner {
        &self.owner
    }

    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    fn allows(&self, part: LimitPart, item: &str) -> bool {
        self.sets
            .iter()
            .filter(|set| set.part == part)
            .all(|set| set.items.matches(item) == set.only)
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
        self.levels
            .iter()
            .any(|level| level.sets.iter().any(|set| set.part == part))
    }

    pub fn check(&self, part: LimitPart, item: &str) -> Result<(), Blocked> {
        if part == LimitPart::Tool && CARRIER_TOOLS.contains(&item) {
            return Ok(());
        }
        match self.levels.iter().find(|level| !level.allows(part, item)) {
            None => Ok(()),
            Some(level) => Err(Blocked {
                part,
                item: item.to_owned(),
                by: level.owner.clone(),
            }),
        }
    }

    pub fn allows(&self, part: LimitPart, item: &str) -> bool {
        self.check(part, item).is_ok()
    }

    /// The calls every level refuses, with the level that does.
    pub fn blocked_calls(&self) -> impl Iterator<Item = (&LevelOwner, &BlockedCall)> {
        self.levels
            .iter()
            .flat_map(|level| level.limits.blocked.iter().map(|call| (&level.owner, call)))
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
    fn a_refusal_names_the_item_and_the_level() {
        let owner = LevelOwner::Space {
            id: SpaceId::generate(),
            name: "Release".into(),
        };
        let limits: Limits = serde_json::from_str(r#"{"tools":{"except":["shell"]}}"#).unwrap();
        let limits = EffectiveLimits::new(vec![Arc::new(Level::new(owner, limits).unwrap())]);
        assert_eq!(
            limits
                .check(LimitPart::Tool, "shell")
                .unwrap_err()
                .to_string(),
            "The space \"Release\" blocks the tool shell"
        );
    }
}
