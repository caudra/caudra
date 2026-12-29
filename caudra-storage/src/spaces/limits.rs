//! What one level of the space tree allows, as stored and exchanged. Deciding
//! what a chain of levels allows is `caudra-config`'s job.

use std::collections::BTreeSet;
use std::fmt;
use std::mem;
use std::ops::Range;

use jiff::ToSpan;
use jiff::civil::Date;
use serde::{Deserialize, Serialize};

use crate::format_integer;
use crate::thinking::effort_rank;

const MAX_LIMITS_BYTES: usize = 256 * 1024;
/// The part of the limits that names blocked calls.
pub const BLOCKED: &str = "blocked";
/// The part of the limits that leaves the shell only commands that read.
pub const READ_ONLY_COMMANDS: &str = "read_only_commands";
/// The part of the limits that keeps file changes in the projects of the space.
pub const CHANGES_ONLY_IN_PROJECTS: &str = "changes_only_in_projects";
const EFFORT: &str = "effort";
const BUDGET: &str = "budget";
/// The part of the limits that names provider accounts.
pub(crate) const PROVIDER_ACCOUNTS: &str = "provider_accounts";
/// Between the provider and the model of `anthropic/claude-opus-5`.
const MODEL_SEPARATOR: char = '/';
/// Between the provider and the account of `anthropic:work`.
pub(crate) const ACCOUNT_SEPARATOR: char = ':';
pub(super) const MICROS_PER_USD: f64 = 1_000_000.0;
const EPOCH: Date = Date::constant(1970, 1, 1);
const DAYS_PER_WEEK: u64 = 7;
/// How many days after a Monday the epoch was.
const EPOCH_WEEKDAY: u64 = 3;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LimitsError {
    #[error("{0:?} is not an effort level")]
    Effort(String),
    #[error("a budget needs a dollar amount or a token count")]
    EmptyBudget,
    #[error("a budget in dollars must be zero or more")]
    BudgetUsd,
    #[error("{0} holds an empty name")]
    EmptyItem(&'static str),
    #[error("these limits are larger than {MAX_LIMITS_BYTES} bytes")]
    TooLarge,
}

impl LimitsError {
    /// The part of the limits that is wrong, `None` when it is all of them.
    pub fn part(&self) -> Option<&'static str> {
        match self {
            Self::Effort(_) => Some(EFFORT),
            Self::EmptyBudget | Self::BudgetUsd => Some(BUDGET),
            Self::EmptyItem(part) => Some(part),
            Self::TooLarge => None,
        }
    }
}

/// Which items of one kind a level allows. `Only` also blocks items that
/// appear later, `Except` also allows them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemSet {
    Only(BTreeSet<String>),
    Except(BTreeSet<String>),
}

impl ItemSet {
    pub fn items(&self) -> &BTreeSet<String> {
        match self {
            Self::Only(items) | Self::Except(items) => items,
        }
    }

    /// Whether it leaves nothing out, which is no limit.
    fn allows_all(&self) -> bool {
        matches!(self, Self::Except(items) if items.is_empty())
    }

    /// Gives the items that `renamed` has another name for that name, and
    /// tells whether there was one.
    fn rename(&mut self, renamed: impl Fn(&str) -> Option<String>) -> bool {
        let (Self::Only(items) | Self::Except(items)) = self;
        let mut changed = false;
        *items = mem::take(items)
            .into_iter()
            .map(|item| match renamed(&item) {
                Some(name) => {
                    changed = true;
                    name
                }
                None => item,
            })
            .collect();
        changed
    }
}

impl fmt::Display for ItemSet {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (named, unnamed) = match self {
            Self::Only(_) => ("only ", "none"),
            Self::Except(_) => ("all except ", "all"),
        };
        if self.items().is_empty() {
            return formatter.write_str(unnamed);
        }
        formatter.write_str(named)?;
        for (index, item) in self.items().iter().enumerate() {
            let separator = if index == 0 { "" } else { ", " };
            write!(formatter, "{separator}{item}")?;
        }
        Ok(())
    }
}

/// Model specs, or patterns of them, for each kind of model.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelLimits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<ItemSet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decisions: Option<ItemSet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embeddings: Option<ItemSet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub images: Option<ItemSet>,
}

/// Calls that are always refused: those of `tool` that `scope` covers, read
/// the way a permission rule reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlockedCall {
    pub tool: String,
    pub scope: String,
}

impl fmt::Display for BlockedCall {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} {}", self.tool, self.scope)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetPeriod {
    Day,
    Week,
    Month,
}

impl BudgetPeriod {
    /// The UTC days, counted from the epoch, of the period `day` falls in.
    /// Weeks start on Monday.
    pub fn around(self, day: u64) -> Range<u64> {
        match self {
            Self::Day => day..day + 1,
            Self::Week => {
                let start = day.saturating_sub((day + EPOCH_WEEKDAY) % DAYS_PER_WEEK);
                start..start + DAYS_PER_WEEK
            }
            Self::Month => {
                let first = date_of(day).first_of_month();
                day_number(first)..day_number(first.saturating_add(1.month()))
            }
        }
    }

    const fn noun(self) -> &'static str {
        match self {
            Self::Day => "day",
            Self::Week => "week",
            Self::Month => "month",
        }
    }

    /// The current one, as in `$12.30 this week`.
    pub const fn current(self) -> &'static str {
        match self {
            Self::Day => "today",
            Self::Week => "this week",
            Self::Month => "this month",
        }
    }
}

/// The date of the UTC day `day` counts from the epoch.
pub fn date_of(day: u64) -> Date {
    EPOCH.saturating_add(i64::try_from(day).unwrap_or(i64::MAX).days())
}

fn day_number(date: Date) -> u64 {
    let days = EPOCH.until(date).map_or(0, |span| span.get_days());
    u64::try_from(days).unwrap_or_default()
}

/// The most a space and everything inside it may spend in each UTC period, in
/// dollars at list price, in tokens, or both.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
    pub per: BudgetPeriod,
}

/// [`Limits::validate`] refuses an amount that is not a number.
impl Eq for Budget {}

impl Budget {
    /// The dollar amount in millionths.
    pub fn micros(&self) -> Option<u64> {
        self.usd.map(|usd| (usd * MICROS_PER_USD).round() as u64)
    }
}

impl fmt::Display for Budget {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(usd) = self.usd {
            let cents = if usd.fract() == 0.0 { 0 } else { 2 };
            write!(formatter, "${usd:.cents$}")?;
        }
        if self.usd.is_some() && self.tokens.is_some() {
            formatter.write_str(" or ")?;
        }
        if let Some(tokens) = self.tokens {
            write!(formatter, "{} tokens", format_integer(tokens))?;
        }
        write!(formatter, " a {}", self.per.noun())
    }
}

/// One level's limits. A missing part adds nothing to what the levels above
/// already say. Unknown parts fail to parse, so a build that cannot enforce a
/// limit never drops it silently.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<ItemSet>,
    /// Whether the shell runs only commands that read.
    #[serde(default, skip_serializing_if = "is_default")]
    pub read_only_commands: bool,
    /// Whether tools change files only in the projects of the space.
    #[serde(default, skip_serializing_if = "is_default")]
    pub changes_only_in_projects: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked: Vec<BlockedCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub websites: Option<ItemSet>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub models: ModelLimits,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_accounts: Option<ItemSet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profiles: Option<ItemSet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills: Option<ItemSet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_servers: Option<ItemSet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connections: Option<ItemSet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repositories: Option<ItemSet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<Budget>,
}

impl Limits {
    /// Whether nothing is limited.
    pub fn is_empty(&self) -> bool {
        !self.read_only_commands
            && !self.changes_only_in_projects
            && self.effort.is_none()
            && self.budget.is_none()
            && self.blocked.is_empty()
            && self.sets().next().is_none()
    }

    pub fn validate(&self) -> Result<(), LimitsError> {
        if let Some(effort) = &self.effort
            && effort_rank(effort).is_none()
        {
            return Err(LimitsError::Effort(effort.clone()));
        }
        if let Some(budget) = &self.budget {
            if budget.usd.is_none() && budget.tokens.is_none() {
                return Err(LimitsError::EmptyBudget);
            }
            if budget.usd.is_some_and(|usd| !usd.is_finite() || usd < 0.0) {
                return Err(LimitsError::BudgetUsd);
            }
        }
        for (part, set) in self.sets() {
            if set.items().iter().any(|item| item.trim().is_empty()) {
                return Err(LimitsError::EmptyItem(part));
            }
        }
        let blank = |call: &BlockedCall| {
            [&call.tool, &call.scope]
                .iter()
                .any(|name| name.trim().is_empty())
        };
        if self.blocked.iter().any(blank) {
            return Err(LimitsError::EmptyItem(BLOCKED));
        }
        if serde_json::to_string(self).is_ok_and(|text| text.len() > MAX_LIMITS_BYTES) {
            return Err(LimitsError::TooLarge);
        }
        Ok(())
    }

    /// Every part that limits which items may be used, by its name.
    pub fn sets(&self) -> impl Iterator<Item = (&'static str, &ItemSet)> {
        [
            ("tools", &self.tools),
            ("websites", &self.websites),
            ("models.chat", &self.models.chat),
            ("models.decisions", &self.models.decisions),
            ("models.embeddings", &self.models.embeddings),
            ("models.images", &self.models.images),
            (PROVIDER_ACCOUNTS, &self.provider_accounts),
            ("profiles", &self.profiles),
            ("skills", &self.skills),
            ("mcp_servers", &self.mcp_servers),
            ("connections", &self.connections),
            ("repositories", &self.repositories),
        ]
        .into_iter()
        .filter_map(|(part, set)| Some((part, set.as_ref()?)))
        .filter(|(_, set)| !set.allows_all())
    }

    /// Follows the provider `from`, which is called `to` now, and tells
    /// whether a model or an account of it is named.
    pub(crate) fn rename_provider(&mut self, from: &str, to: &str) -> bool {
        let models = &mut self.models;
        [
            (&mut models.chat, MODEL_SEPARATOR),
            (&mut models.decisions, MODEL_SEPARATOR),
            (&mut models.embeddings, MODEL_SEPARATOR),
            (&mut models.images, MODEL_SEPARATOR),
            (&mut self.provider_accounts, ACCOUNT_SEPARATOR),
        ]
        .into_iter()
        .fold(false, |changed, (set, separator)| {
            let renamed = |item: &str| {
                let (provider, rest) = item.split_once(separator)?;
                (provider == from).then(|| format!("{to}{separator}{rest}"))
            };
            set.as_mut().is_some_and(|set| set.rename(renamed)) | changed
        })
    }

    /// Follows the account `from` of `provider`, which is called `to` now, and
    /// tells whether it is named.
    pub(crate) fn rename_provider_account(&mut self, provider: &str, from: &str, to: &str) -> bool {
        let account = |name: &str| format!("{provider}{ACCOUNT_SEPARATOR}{name}");
        let from = account(from);
        self.provider_accounts
            .as_mut()
            .is_some_and(|set| set.rename(|item| (item == from).then(|| account(to))))
    }

    /// Every part that says something, by its name, in words.
    pub fn parts(&self) -> Vec<(&'static str, String)> {
        let mut parts: Vec<_> = self
            .sets()
            .map(|(part, set)| (part, set.to_string()))
            .collect();
        if self.read_only_commands {
            parts.push(("commands", "only read-only".to_owned()));
        }
        if self.changes_only_in_projects {
            parts.push(("file changes", "only in projects".to_owned()));
        }
        if !self.blocked.is_empty() {
            let calls: Vec<_> = self.blocked.iter().map(ToString::to_string).collect();
            parts.push((BLOCKED, calls.join(", ")));
        }
        if let Some(effort) = &self.effort {
            parts.push((EFFORT, format!("at most {effort}")));
        }
        if let Some(budget) = &self.budget {
            parts.push((BUDGET, budget.to_string()));
        }
        parts
    }
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    #[test_case(r#"{"tools":{"only":["read"]},"budget":{"usd":20.0,"per":"day"}}"#; "set_and_budget")]
    #[test_case(r#"{"models":{"chat":{"except":["openai/*"]}},"effort":"high"}"#; "models_and_effort")]
    #[test_case(r#"{"blocked":[{"tool":"shell","scope":"git push *"}]}"#; "blocked_calls")]
    #[test_case(r#"{"tools":{"except":["browser"]},"read_only_commands":true}"#; "read_only_commands")]
    #[test_case(r#"{"read_only_commands":true,"changes_only_in_projects":true,"blocked":[{"tool":"shell","scope":"rm *"}]}"#; "changes_only_in_projects")]
    #[test_case("{}"; "empty")]
    fn limits_keep_their_text(text: &str) {
        let limits: Limits = serde_json::from_str(text).unwrap();
        limits.validate().unwrap();
        assert_eq!(serde_json::to_string(&limits).unwrap(), text);
    }

    #[test_case(BudgetPeriod::Day, "2026-12-24", "2026-12-24", "2026-12-25"; "day")]
    #[test_case(BudgetPeriod::Week, "2026-12-27", "2026-12-21", "2026-12-28"; "a_week_ends_on_sunday")]
    #[test_case(BudgetPeriod::Week, "2026-12-28", "2026-12-28", "2027-01-04"; "a_week_starts_on_monday")]
    #[test_case(BudgetPeriod::Month, "2026-12-31", "2026-12-01", "2027-01-01"; "month_over_the_year")]
    fn a_period_covers_its_utc_days(per: BudgetPeriod, day: &str, first: &str, next: &str) {
        let period = per.around(day_number(day.parse().unwrap()));
        assert_eq!(date_of(period.start).to_string(), first);
        assert_eq!(date_of(period.end).to_string(), next);
    }

    #[test_case(r#"{"usd":20.0,"per":"day"}"#, "$20 a day"; "whole_dollars")]
    #[test_case(r#"{"usd":0.5,"tokens":9000,"per":"week"}"#, "$0.50 or 9,000 tokens a week"; "both")]
    fn a_budget_reads_as_a_phrase(text: &str, expected: &str) {
        let budget: Budget = serde_json::from_str(text).unwrap();
        assert_eq!(budget.to_string(), expected);
    }

    #[test_case(r#"{"only":["read","shell"]}"#, "only read, shell"; "some")]
    #[test_case(r#"{"except":["shell"]}"#, "all except shell"; "all_but_one")]
    #[test_case(r#"{"only":[]}"#, "none"; "none")]
    fn a_set_reads_as_a_phrase(text: &str, expected: &str) {
        let set: ItemSet = serde_json::from_str(text).unwrap();
        assert_eq!(set.to_string(), expected);
    }

    #[test_case(
        r#"{"models":{"chat":{"only":["work/*","work/a","workshop/a"]}}}"#,
        r#"{"models":{"chat":{"only":["team/*","team/a","workshop/a"]}}}"#;
        "models"
    )]
    #[test_case(
        r#"{"models":{"images":{"except":["work/a"]}},"provider_accounts":{"only":["work:*","other:work"]}}"#,
        r#"{"models":{"images":{"except":["team/a"]}},"provider_accounts":{"only":["other:work","team:*"]}}"#;
        "accounts"
    )]
    #[test_case(r#"{"tools":{"except":["work/a"]}}"#, r#"{"tools":{"except":["work/a"]}}"#; "no_model")]
    fn limits_follow_a_renamed_provider(before: &str, after: &str) {
        let mut limits: Limits = serde_json::from_str(before).unwrap();
        assert_eq!(limits.rename_provider("work", "team"), before != after);
        assert_eq!(serde_json::to_string(&limits).unwrap(), after);
        assert!(!limits.rename_provider("work", "team"));
    }

    #[test_case("openai:work", "openai:team"; "named")]
    #[test_case("openai:workshop", "openai:workshop"; "longer_name")]
    #[test_case("anthropic:work", "anthropic:work"; "other_provider")]
    #[test_case("openai:*", "openai:*"; "every_account")]
    fn limits_follow_a_renamed_account(before: &str, after: &str) {
        let accounts = |name: &str| Limits {
            provider_accounts: Some(ItemSet::Except([name.to_owned()].into())),
            ..Limits::default()
        };
        let mut limits = accounts(before);
        let renamed = limits.rename_provider_account("openai", "work", "team");
        assert_eq!((limits, renamed), (accounts(after), before != after));
    }

    #[test_case("{}", true; "nothing")]
    #[test_case(r#"{"models":{"chat":{"except":[]}},"repositories":{"except":[]}}"#, true; "all_except_nothing")]
    #[test_case(r#"{"tools":{"except":["shell"]}}"#, false; "all_except_one")]
    #[test_case(r#"{"tools":{"only":[]}}"#, false; "only_nothing")]
    #[test_case(r#"{"read_only_commands":true}"#, false; "read_only_commands")]
    #[test_case(r#"{"read_only_commands":false}"#, true; "every_command")]
    #[test_case(r#"{"changes_only_in_projects":true}"#, false; "changes_only_in_projects")]
    #[test_case(r#"{"changes_only_in_projects":false}"#, true; "changes_everywhere")]
    #[test_case(r#"{"effort":"low"}"#, false; "an_effort")]
    #[test_case(r#"{"budget":{"tokens":1,"per":"day"}}"#, false; "a_budget")]
    #[test_case(r#"{"blocked":[{"tool":"shell","scope":"rm *"}]}"#, false; "a_blocked_call")]
    fn limits_are_empty_while_nothing_is_limited(text: &str, empty: bool) {
        let limits: Limits = serde_json::from_str(text).unwrap();
        assert_eq!(limits.is_empty(), empty);
        assert_eq!(limits.parts().is_empty(), empty);
    }

    #[test_case(r#"{"unknown":1}"#; "part")]
    #[test_case(r#"{"tools":{"maybe":[]}}"#; "set")]
    #[test_case(r#"{"budget":{"usd":1.0,"per":"year"}}"#; "period")]
    fn an_unknown_limit_never_parses(text: &str) {
        assert!(serde_json::from_str::<Limits>(text).is_err());
    }

    #[test_case(r#"{"effort":"huge"}"#, LimitsError::Effort("huge".into()); "effort")]
    #[test_case(r#"{"budget":{"per":"day"}}"#, LimitsError::EmptyBudget; "empty_budget")]
    #[test_case(r#"{"budget":{"usd":-1.0,"per":"day"}}"#, LimitsError::BudgetUsd; "negative_budget")]
    #[test_case(r#"{"skills":{"only":[" "]}}"#, LimitsError::EmptyItem("skills"); "blank_item")]
    #[test_case(r#"{"blocked":[{"tool":"shell","scope":""}]}"#, LimitsError::EmptyItem("blocked"); "blank_scope")]
    fn invalid_limits_are_refused(text: &str, expected: LimitsError) {
        let limits: Limits = serde_json::from_str(text).unwrap();
        assert_eq!(limits.validate(), Err(expected));
    }
}
