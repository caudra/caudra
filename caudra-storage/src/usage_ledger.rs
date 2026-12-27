//! Lifetime spend, kept apart from the sessions that produced it.
//!
//! Forgetting a session erases its `model_usage` rows through a foreign key.
//! That is the right behaviour for a transcript and the wrong one for money, so
//! every turn also lands here, in an hourly bucket that names no session. The
//! ledger always writes to the persistent root: an ephemeral run keeps no
//! transcript but still spent real money, so its rows are recorded with
//! `ephemeral` set rather than discarded with the volatile directory.
//!
//! The write cannot share a transaction with the session save, because in an
//! ephemeral run the two target different files. A crash between them loses at
//! most the last turn's accounting.

pub mod inference;

use std::cmp::Ordering;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::mem;
use std::ops::AddAssign;

use jiff::tz::TimeZone;
use jiff::{Span, Timestamp, ZonedDateTime};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::cache_warming::WarmingSummary;
use crate::endpoint_usage::{EndpointOwner, UNGROUPED, UsageClass, endpoint_groups};
use crate::id::SessionId;
use crate::sessions::{
    LedgerEntry, ProviderKeys, SessionDatabase, SessionError, StoredTokenUsage, UsageBucket,
    cache_hit_rate,
};
use crate::usage_place::Place;
use crate::{StateClass, StateDir, now_epoch};

pub const BUCKET_SECONDS: u64 = 60 * 60;
const MONTH_FORMAT: &str = "%Y-%m";
pub const MAX_KEYS: usize = 50;
/// Between the provider and the account in an account row's label.
const ACCOUNT_SEPARATOR: char = '/';
pub const MAX_SERIES_POINTS: i64 = 1_000;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct UsageFilters {
    /// A provider with the endpoints whose spend counts under it, or one
    /// endpoint.
    pub provider: Option<String>,
    pub provider_account: Option<(String, String)>,
    pub model: Option<(String, String)>,
    /// A project root, as [`crate::usage_place::Place`] names it.
    pub project: Option<String>,
    /// A worktree root, as [`crate::usage_place::Place`] names it.
    pub worktree: Option<String>,
    pub purpose: Option<String>,
}

#[derive(Debug, Clone)]
pub struct UsageQuery {
    pub from: Option<i64>,
    pub to: i64,
    pub filters: UsageFilters,
}

#[derive(Debug, Error)]
pub enum UsageReportError {
    #[error(
        "This range covers more than {MAX_SERIES_POINTS} intervals; shorten the range or choose a larger step"
    )]
    TooManyPoints,
    #[error("Invalid report range: {0}")]
    InvalidRange(#[from] jiff::Error),
    #[error(transparent)]
    Storage(#[from] SessionError),
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    Hour,
    #[default]
    Day,
    Week,
    Month,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Split {
    Provider,
    ProviderAccount,
    #[default]
    Model,
    Project,
    Worktree,
    Purpose,
    TokenType,
}

impl Split {
    /// [`Self::label`], with an endpoint's spend under the provider row
    /// `groups` nests it in, and its spend on an account under that
    /// provider's account.
    fn grouped_label(
        &self,
        bucket: &UsageBucket,
        groups: &BTreeMap<String, String>,
    ) -> Option<String> {
        let label = self.label(bucket)?;
        Some(match self {
            Self::Provider => groups.get(&label).cloned().unwrap_or(label),
            Self::ProviderAccount => account_group(&bucket.provider, groups)
                .map_or(label, |group| {
                    format!("{group}{ACCOUNT_SEPARATOR}{}", bucket.provider_account)
                }),
            _ => label,
        })
    }

    fn label(&self, bucket: &UsageBucket) -> Option<String> {
        Some(match self {
            Self::Provider => bucket.provider.clone(),
            Self::ProviderAccount if !bucket.provider_account.is_empty() => {
                format!(
                    "{}{ACCOUNT_SEPARATOR}{}",
                    bucket.provider, bucket.provider_account
                )
            }
            Self::Model => format!("{}/{}", bucket.provider, bucket.model),
            Self::Project => bucket.project.clone(),
            Self::Worktree => bucket.worktree.clone(),
            Self::Purpose => bucket.purpose.clone(),
            Self::TokenType | Self::ProviderAccount => return None,
        })
    }
}

impl Step {
    fn start(&self, second: i64, tz: &TimeZone) -> Result<ZonedDateTime, jiff::Error> {
        let local = Timestamp::from_second(second)?.to_zoned_datetime(tz.clone());
        let date = local.date();
        match self {
            Self::Hour => local.with().minute(0).second(0).build(),
            Self::Day => local.start_of_day(),
            Self::Week => date
                .checked_sub(Span::new().days(date.weekday().to_monday_zero_offset()))?
                .to_zoned_datetime(tz.clone())?
                .start_of_day(),
            Self::Month => date
                .first_of_month()
                .to_zoned_datetime(tz.clone())?
                .start_of_day(),
        }
    }

    fn validate_range(
        &self,
        from: Option<i64>,
        to: i64,
        tz: &TimeZone,
    ) -> Result<(), UsageReportError> {
        let Some(from) = from.filter(|start| *start < to) else {
            return Ok(());
        };
        let first = self.start(from, tz)?;
        let last = self.start(to - 1, tz)?;
        let steps = match self {
            Self::Hour => first
                .timestamp()
                .duration_until(last.timestamp())
                .as_hours(),
            Self::Day => first.date().duration_until(last.date()).as_hours() / 24,
            Self::Week => first.date().duration_until(last.date()).as_hours() / (7 * 24),
            Self::Month => {
                i64::from(last.year() - first.year()) * 12 + i64::from(last.month() - first.month())
            }
        };
        if steps >= MAX_SERIES_POINTS {
            return Err(UsageReportError::TooManyPoints);
        }
        Ok(())
    }
}

#[derive(Debug, Default, Serialize)]
pub struct UsageTotals {
    pub input: u64,
    pub output: u64,
    pub cache_creation: u64,
    pub cache_read: u64,
    pub cost: f64,
    pub subscription_cost: f64,
    pub ephemeral_cost: f64,
    pub priced_turns: u64,
    pub unpriced_turns: u64,
}

impl UsageTotals {
    fn of(buckets: &[UsageBucket]) -> Self {
        let mut totals = Self::default();
        for bucket in buckets {
            totals.input += bucket.input;
            totals.output += bucket.output;
            totals.cache_creation += bucket.cache_creation;
            totals.cache_read += bucket.cache_read;
            bucket.add_cost(&mut totals.cost, &mut totals.subscription_cost);
            if bucket.ephemeral {
                totals.ephemeral_cost += bucket.cost;
            }
            totals.priced_turns += bucket.priced_turns;
            totals.unpriced_turns += bucket.unpriced_turns;
        }
        totals
    }
}

#[derive(Debug, Serialize)]
pub struct Breakdown {
    pub rows: Vec<UsageSlice>,
    pub other: Option<UsageSlice>,
    /// The label of each row `other` takes in, and of the endpoints nested
    /// under it.
    #[serde(skip)]
    pub other_labels: Vec<String>,
}

impl Breakdown {
    fn capped(mut rows: Vec<UsageSlice>) -> Self {
        let mut other_labels = Vec::new();
        let other = (rows.len() > MAX_KEYS).then(|| {
            let mut other = UsageSlice::default();
            for row in rows.drain(MAX_KEYS..) {
                other += &row;
                other_labels.extend(row.endpoints.into_iter().map(|endpoint| endpoint.label));
                other_labels.push(row.label);
            }
            other
        });
        Self {
            rows,
            other,
            other_labels,
        }
    }

    /// The label of every row, those `other` takes in and the endpoints
    /// nested under each too.
    pub fn labels(&self) -> impl Iterator<Item = &str> {
        self.rows
            .iter()
            .flat_map(|row| [row].into_iter().chain(&row.endpoints))
            .map(|row| row.label.as_str())
            .chain(self.other_labels.iter().map(String::as_str))
    }
}

#[derive(Debug, Serialize)]
pub struct Breakdowns {
    pub provider: Breakdown,
    pub provider_account: Breakdown,
    pub model: Breakdown,
    pub project: Breakdown,
    /// Each row names its project too.
    pub worktree: Breakdown,
    pub purpose: Breakdown,
}

#[derive(Debug, Default, Serialize)]
pub struct Part {
    pub cost: f64,
    pub subscription_cost: f64,
    pub tokens: u64,
    pub turns: u64,
}

impl Breakdowns {
    fn kept_keys(&self, split: &Split) -> BTreeSet<&str> {
        let rows = match split {
            Split::Provider => &self.provider.rows,
            Split::ProviderAccount => &self.provider_account.rows,
            Split::Model => &self.model.rows,
            Split::Project => &self.project.rows,
            Split::Worktree => &self.worktree.rows,
            Split::Purpose => &self.purpose.rows,
            Split::TokenType => return BTreeSet::new(),
        };
        rows.iter().map(|row| row.label.as_str()).collect()
    }
}

#[derive(Debug, Serialize)]
pub struct SeriesPoint {
    pub start: i64,
    pub parts: BTreeMap<String, Part>,
    pub other: Option<Part>,
}

#[derive(Debug, Serialize)]
pub struct Series {
    pub step: Step,
    pub split: Split,
    pub points: Vec<SeriesPoint>,
}

#[derive(Debug, Serialize)]
pub struct UsageReport {
    pub since: Option<i64>,
    pub totals: UsageTotals,
    pub previous: Option<UsageTotals>,
    pub breakdowns: Breakdowns,
    pub series: Series,
    /// Every project and worktree with usage in the range under the other
    /// filters, so a picker lists a chosen one's siblings and the ones a
    /// capped breakdown leaves out.
    pub places: Vec<Place>,
}

#[derive(Debug, Serialize)]
pub struct SessionIdentity {
    pub id: SessionId,
    pub title: String,
    pub cwd: String,
    /// Where the ledger placed `cwd`, else where it resolves now, see
    /// [`crate::usage_place::Place`].
    pub project: String,
    pub worktree: String,
    pub model: String,
    pub updated_at: i64,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct SessionAmounts {
    pub input: u64,
    pub output: u64,
    pub cache_creation: u64,
    pub cache_read: u64,
    pub cost: Option<f64>,
    pub subscription_cost: Option<f64>,
}

impl From<StoredTokenUsage> for SessionAmounts {
    fn from(usage: StoredTokenUsage) -> Self {
        Self {
            input: usage.input,
            output: usage.output,
            cache_creation: usage.cache_creation,
            cache_read: usage.cache_read,
            cost: usage.cost,
            subscription_cost: usage.subscription_cost,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct SessionRow {
    #[serde(flatten)]
    pub session: SessionIdentity,
    #[serde(flatten)]
    pub totals: SessionAmounts,
}

#[derive(Debug, Serialize)]
pub struct SessionSlice {
    pub label: String,
    #[serde(flatten)]
    pub amounts: SessionAmounts,
}

#[derive(Debug, Serialize)]
pub struct SessionUsage {
    #[serde(flatten)]
    pub session: SessionIdentity,
    pub totals: SessionAmounts,
    pub by_model: Vec<SessionSlice>,
    pub by_purpose: Vec<SessionSlice>,
}

/// Why a model was called. Chat is the conversation itself; the rest is what
/// Caudra spends on the user's behalf without being asked, which is exactly the
/// spend a bill is queried about. The model alone cannot answer that: a goal
/// evaluated by the chat model is indistinguishable from the chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LedgerPurpose {
    Chat,
    Goal,
    Compaction,
    Title,
    Btw,
    Incognito,
    Extract,
    ChangeRequest,
    ToolJsonRepair,
    Decision,
    Embedding,
    Image,
    Memory,
    Autopilot,
    CacheWarm,
    Learning,
    Browser,
    Computer,
    /// An app's own calls, such as its `ctx.decisions`, which no session makes.
    App,
    /// One request of the caller's own, without an agent: `--bare`, `caudra batch`,
    /// or the `code` tool's `models`.
    Structured,
}

impl LedgerPurpose {
    pub const fn storage_name(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Goal => "goal",
            Self::Compaction => "compaction",
            Self::Title => "title",
            Self::Btw => "btw",
            Self::Incognito => "incognito",
            Self::Extract => "extract",
            Self::ChangeRequest => "change_request",
            Self::ToolJsonRepair => "tool_json_repair",
            Self::Decision => "decision",
            Self::Embedding => "embedding",
            Self::Image => "image",
            Self::Memory => "memory",
            Self::Autopilot => "autopilot",
            Self::CacheWarm => "cache_warm",
            Self::Learning => "learning",
            Self::Browser => "browser",
            Self::Computer => "computer",
            Self::App => "app",
            Self::Structured => "structured",
        }
    }

    pub fn from_storage_name(value: &str) -> Option<Self> {
        match value {
            "chat" => Some(Self::Chat),
            "goal" => Some(Self::Goal),
            "compaction" => Some(Self::Compaction),
            "title" => Some(Self::Title),
            "btw" => Some(Self::Btw),
            "incognito" => Some(Self::Incognito),
            "extract" => Some(Self::Extract),
            "change_request" => Some(Self::ChangeRequest),
            "tool_json_repair" => Some(Self::ToolJsonRepair),
            "decision" => Some(Self::Decision),
            "embedding" => Some(Self::Embedding),
            "image" => Some(Self::Image),
            "memory" => Some(Self::Memory),
            "autopilot" => Some(Self::Autopilot),
            "cache_warm" => Some(Self::CacheWarm),
            "learning" => Some(Self::Learning),
            "browser" => Some(Self::Browser),
            "computer" => Some(Self::Computer),
            "app" => Some(Self::App),
            "structured" => Some(Self::Structured),
            _ => None,
        }
    }

    /// Whether whoever spends writes the ledger row itself, so a runtime that also
    /// sees the spend as an event must not write another.
    pub const fn ledgered_at_source(self) -> bool {
        matches!(
            self,
            Self::Decision | Self::Memory | Self::Learning | Self::App | Self::Incognito
        )
    }

    /// Whether a missing cost must stay missing. Its tokens are not chat
    /// tokens, so pricing them at the session model's rates would invent one.
    pub const fn never_estimated(self) -> bool {
        matches!(
            self,
            Self::Decision | Self::Embedding | Self::Image | Self::App
        )
    }
}

/// One turn's contribution, before it is folded into its bucket.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnUsage {
    pub provider: String,
    /// The provider account that answered, empty when unknown.
    pub provider_account: String,
    pub model: String,
    pub cwd: String,
    pub purpose: LedgerPurpose,
    pub input: u64,
    pub output: u64,
    pub cache_creation: u64,
    pub cache_read: u64,
    /// `None` when the model has no price. Counted as an unpriced turn so a
    /// lifetime total can say how much of itself is missing.
    pub cost: Option<f64>,
    /// True when a subscription already covers this turn, so `cost` is the API
    /// list price for its tokens rather than money anyone owes.
    pub subscription: bool,
}

impl TurnUsage {
    /// The ledger row this turn adds to, in the bucket `now` falls in.
    pub fn entry(&self, now: u64, ephemeral: bool) -> LedgerEntry<'_> {
        LedgerEntry {
            bucket_start: bucket_for(now),
            provider: &self.provider,
            provider_account: &self.provider_account,
            model: &self.model,
            cwd: &self.cwd,
            purpose: self.purpose,
            ephemeral,
            subscription: self.subscription,
            usage: StoredTokenUsage {
                input: self.input,
                output: self.output,
                cache_creation: self.cache_creation,
                cache_read: self.cache_read,
                cost: self.cost,
                subscription_cost: None,
                no_cost_estimate: self.purpose.never_estimated(),
            },
            cost: self.cost,
        }
    }
}

pub fn bucket_for(epoch_seconds: u64) -> i64 {
    (epoch_seconds - epoch_seconds % BUCKET_SECONDS) as i64
}

/// A handle for several ledger operations in a row. Recording holds one open
/// across a run rather than paying for a connection per turn.
pub struct UsageLedger {
    database: SessionDatabase,
    ephemeral: bool,
}

impl UsageLedger {
    /// The ledger lives with credentials and preferences, not with sessions, so
    /// an ephemeral run reaches the real root here rather than its volatile
    /// copy, and marks what it writes.
    pub fn open(dir: &StateDir) -> Result<Self, SessionError> {
        Ok(Self {
            database: SessionDatabase::open_state(&dir.for_class(StateClass::Persistent))?,
            ephemeral: dir.is_ephemeral(),
        })
    }

    pub fn record(&self, turn: &TurnUsage) -> Result<(), SessionError> {
        self.record_at(turn, now_epoch())
    }

    pub fn record_at(&self, turn: &TurnUsage, now: u64) -> Result<(), SessionError> {
        self.database.record_usage(&turn.entry(now, self.ephemeral))
    }

    pub fn buckets(&self, since: Option<i64>) -> Result<Vec<UsageBucket>, SessionError> {
        self.database.usage_buckets(since)
    }

    pub fn prune_before(&self, bucket_start: i64) -> Result<usize, SessionError> {
        self.database.prune_usage_before(bucket_start)
    }

    pub fn lifetime(&self) -> Result<LifetimeUsage, SessionError> {
        Ok(summarize(&self.buckets(None)?))
    }

    /// [`Self::lifetime`] of one project, whose `by_project` holds that
    /// project alone, with its worktrees.
    pub fn project_lifetime(&self, project: &str) -> Result<LifetimeUsage, SessionError> {
        let query = UsageQuery {
            from: None,
            to: i64::MAX,
            filters: UsageFilters {
                project: Some(project.to_owned()),
                ..UsageFilters::default()
            },
        };
        Ok(summarize(
            &self
                .database
                .usage_buckets_in(&query, &ProviderKeys::default())?,
        ))
    }
}

impl UsageReport {
    /// With `owner`, the provider breakdown and series nest each endpoint's
    /// spend under the provider it names, and its spend on an account under
    /// that provider's account, and a provider or account filter takes in
    /// the endpoints nested under its provider. Without, every endpoint's
    /// spend is a row of its own, as it was before endpoints nested. With
    /// `no_account`, the account breakdown has a row per provider for its
    /// spend with no account recorded, see [`no_account_label`].
    pub fn read(
        database: Option<&SessionDatabase>,
        query: &UsageQuery,
        tz: &TimeZone,
        step: Step,
        split: Split,
        owner: Option<EndpointOwner>,
        no_account: bool,
    ) -> Result<(Self, WarmingSummary), UsageReportError> {
        let (since, previous, buckets, warming, places, groups) = if let Some(database) = database {
            let snapshot = database
                .connection()
                .unchecked_transaction()
                .map_err(SessionError::from)?;
            let groups = match owner {
                Some(owner) => endpoint_groups(
                    database.ledger_endpoints()?.iter().map(String::as_str),
                    owner,
                ),
                None => BTreeMap::new(),
            };
            let providers = ProviderKeys {
                provider: query
                    .filters
                    .provider
                    .as_deref()
                    .map(|provider| provider_keys(provider, &groups)),
                account: query
                    .filters
                    .provider_account
                    .as_ref()
                    .map(|(provider, _)| provider_keys(provider, &groups)),
            };
            let providers = &providers;
            let since = database.usage_since(&query.filters, providers)?;
            step.validate_range(query.from.or(since), query.to, tz)?;
            let previous = query
                .from
                .map(|from| {
                    let lower = i128::from(from) * 2 - i128::from(query.to);
                    database
                        .usage_buckets_in(
                            &UsageQuery {
                                from: Some(i64::try_from(lower).unwrap_or(i64::MIN)),
                                to: from,
                                filters: query.filters.clone(),
                            },
                            providers,
                        )
                        .map(|buckets| UsageTotals::of(&buckets))
                })
                .transpose()?;
            let buckets = database.usage_buckets_in(query, providers)?;
            let places = database.usage_places_in(
                &UsageQuery {
                    from: query.from,
                    to: query.to,
                    filters: UsageFilters {
                        project: None,
                        worktree: None,
                        ..query.filters.clone()
                    },
                },
                providers,
            )?;
            let warming = database.warming_summary(
                None,
                query.from,
                Some(query.to),
                query.filters.project.as_deref(),
                query.filters.worktree.as_deref(),
            )?;
            snapshot.commit().map_err(SessionError::from)?;
            (since, previous, buckets, warming, places, groups)
        } else {
            step.validate_range(query.from, query.to, tz)?;
            (
                None,
                query.from.map(|_| UsageTotals::default()),
                Vec::new(),
                WarmingSummary::new(),
                Vec::new(),
                BTreeMap::new(),
            )
        };
        let capped = |dim| Breakdown::capped(dimension(&buckets, dim));
        let breakdowns = Breakdowns {
            provider: Breakdown::capped(nested(dimension(&buckets, Split::Provider), &groups)),
            provider_account: Breakdown::capped(accounts(&buckets, &groups, no_account)),
            model: capped(Split::Model),
            project: capped(Split::Project),
            worktree: capped(Split::Worktree),
            purpose: capped(Split::Purpose),
        };
        let kept = breakdowns.kept_keys(&split);
        let series = series(&buckets, tz, step, split, kept, &groups, no_account)?;
        Ok((
            Self {
                since,
                totals: UsageTotals::of(&buckets),
                previous,
                breakdowns,
                series,
                places,
            },
            warming,
        ))
    }
}

/// One line of a lifetime breakdown: a provider, a model, a project, a
/// worktree, a purpose, or a month.
#[derive(Debug, Default, Clone, PartialEq, Serialize)]
pub struct UsageSlice {
    pub label: String,
    /// The project a worktree row belongs to; `None` on every other row.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub cost: f64,
    pub subscription_cost: f64,
    pub input: u64,
    pub output: u64,
    pub cache_creation: u64,
    pub cache_read: u64,
    #[serde(skip)]
    pub tokens: u64,
    pub turns: u64,
    /// The endpoints whose spend a provider row nests, already in its
    /// numbers, dearest first; empty on every other row.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub endpoints: Vec<UsageSlice>,
}

impl UsageSlice {
    /// What this slice was worth, whoever paid. Ordering a breakdown by billed
    /// spend alone would tie every row of a subscription-only ledger at zero.
    pub fn priced(&self) -> f64 {
        self.cost + self.subscription_cost
    }

    /// See [`crate::sessions::cache_hit_rate`]. `tokens` includes output, which
    /// was never cacheable, so the denominator is rebuilt from the prompt
    /// counters rather than taken from it.
    pub fn cache_hit_rate(&self) -> Option<f64> {
        cache_hit_rate(
            self.cache_read,
            self.input + self.cache_creation + self.cache_read,
        )
    }
}

/// Everything recorded, folded four ways. Built from the whole table, so it
/// answers "what has this cost me" rather than "what has this session cost me".
#[derive(Debug, Default, Clone, PartialEq)]
pub struct LifetimeUsage {
    pub input: u64,
    pub output: u64,
    pub cache_creation: u64,
    pub cache_read: u64,
    /// USD actually invoiced.
    pub cost: f64,
    /// USD a subscription covered, priced at API rates. Held apart from `cost`
    /// because no bill follows it.
    pub subscription_cost: f64,
    /// Spend from `--ephemeral` runs, already counted in `cost` or
    /// `subscription_cost` depending on who paid for it.
    pub ephemeral_cost: f64,
    pub priced_turns: u64,
    /// Turns whose model had no price. `cost` understates by an unknown
    /// amount rather than by zero, and this is how much of it is unknown.
    pub unpriced_turns: u64,
    /// Start of the oldest bucket still recorded, so a total can say how far
    /// back it reaches.
    pub since: Option<i64>,
    pub by_provider: Vec<UsageSlice>,
    /// `provider/account`, for the turns that know which provider account
    /// answered, and `provider/` for each provider's spend with no account
    /// recorded.
    pub by_provider_account: Vec<UsageSlice>,
    pub by_model: Vec<UsageSlice>,
    pub by_project: Vec<ProjectUsage>,
    pub by_purpose: Vec<UsageSlice>,
    pub by_month: Vec<UsageSlice>,
}

/// One project's spend, and how its checkouts split it.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ProjectUsage {
    /// Labelled with the project root.
    pub usage: UsageSlice,
    /// Labelled with each worktree root, dearest first. The main checkout's
    /// row has the project root as its label.
    pub worktrees: Vec<UsageSlice>,
}

impl LifetimeUsage {
    pub fn total_tokens(&self) -> u64 {
        self.input
            .saturating_add(self.output)
            .saturating_add(self.cache_creation)
            .saturating_add(self.cache_read)
    }

    /// See [`crate::sessions::cache_hit_rate`].
    pub fn cache_hit_rate(&self) -> Option<f64> {
        cache_hit_rate(
            self.cache_read,
            self.input + self.cache_creation + self.cache_read,
        )
    }

    pub fn turns(&self) -> u64 {
        self.priced_turns.saturating_add(self.unpriced_turns)
    }

    pub fn is_empty(&self) -> bool {
        self.turns() == 0 && self.total_tokens() == 0
    }

    /// Nests each endpoint row of `by_provider` under the provider `owner`
    /// names, as [`UsageReport::read`] does.
    pub fn nest_endpoints(&mut self, owner: EndpointOwner) {
        let groups = endpoint_groups(self.by_provider.iter().map(|row| row.label.as_str()), owner);
        self.by_provider = nested(mem::take(&mut self.by_provider), &groups);
        let mut accounts = BTreeMap::new();
        for mut row in mem::take(&mut self.by_provider_account) {
            if let Some((provider, account)) = row.label.split_once(ACCOUNT_SEPARATOR)
                && let Some(group) = account_group(provider, &groups)
            {
                row.label = format!("{group}{ACCOUNT_SEPARATOR}{account}");
            }
            match accounts.entry(row.label.clone()) {
                Entry::Vacant(entry) => {
                    entry.insert(row);
                }
                Entry::Occupied(mut entry) => *entry.get_mut() += &row,
            }
        }
        self.by_provider_account = ranked(accounts);
    }
}

/// The provider an endpoint's account spend counts under, by the endpoint's
/// key, `None` for a provider's key or an endpoint `groups` nests under none.
fn account_group<'a>(provider: &str, groups: &'a BTreeMap<String, String>) -> Option<&'a str> {
    groups
        .get(provider)
        .map(String::as_str)
        .filter(|group| *group != UNGROUPED)
}

/// The account breakdown, with each endpoint's spend on an account under
/// its provider's account, as `groups` nests the endpoint, and with
/// `no_account`, each provider's spend with no account recorded.
fn accounts(
    buckets: &[UsageBucket],
    groups: &BTreeMap<String, String>,
    no_account: bool,
) -> Vec<UsageSlice> {
    let mut rows = BTreeMap::new();
    for bucket in buckets {
        if let Some(label) = account_label(bucket, groups, no_account) {
            add_slice(&mut rows, label, bucket);
        }
    }
    ranked(rows)
}

/// The account key `bucket`'s spend files under, which the account
/// breakdown and the account series share: its provider's account as
/// `groups` nests it, else with `no_account` its provider's row of spend
/// with no account recorded. `None` for spend no account row takes in.
fn account_label(
    bucket: &UsageBucket,
    groups: &BTreeMap<String, String>,
    no_account: bool,
) -> Option<String> {
    Split::ProviderAccount
        .grouped_label(bucket, groups)
        .or_else(|| no_account.then(|| no_account_label(bucket)).flatten())
}

/// The account row of a provider's spend with no account recorded, such as
/// a turn's from before Caudra tracked accounts: `provider/`, an account
/// label with the account left empty. An endpoint's spend has no account to
/// leave out, so it has none.
fn no_account_label(bucket: &UsageBucket) -> Option<String> {
    (bucket.provider_account.is_empty() && UsageClass::of(&bucket.provider).is_none())
        .then(|| format!("{}{ACCOUNT_SEPARATOR}", bucket.provider))
}

/// `rows` with each endpoint row `groups` names moved under its provider
/// row, made when the provider spent nothing itself, whose numbers take
/// in the endpoint's.
fn nested(rows: Vec<UsageSlice>, groups: &BTreeMap<String, String>) -> Vec<UsageSlice> {
    let mut providers = BTreeMap::new();
    let mut endpoints = Vec::new();
    for row in rows {
        match groups.get(&row.label) {
            Some(group) => endpoints.push((group, row)),
            None => {
                providers.insert(row.label.clone(), row);
            }
        }
    }
    for (group, row) in endpoints {
        let provider = providers
            .entry(group.clone())
            .or_insert_with_key(|label| UsageSlice {
                label: label.clone(),
                ..UsageSlice::default()
            });
        *provider += &row;
        provider.endpoints.push(row);
    }
    ranked(providers)
}

/// The provider keys a filter on `provider` takes in, as a JSON array:
/// itself and each endpoint `groups` nests under it.
fn provider_keys(provider: &str, groups: &BTreeMap<String, String>) -> String {
    let keys: Vec<&str> = groups
        .iter()
        .filter(|(_, group)| *group == provider)
        .map(|(key, _)| key.as_str())
        .chain([provider])
        .collect();
    Value::from(keys).to_string()
}

fn summarize(buckets: &[UsageBucket]) -> LifetimeUsage {
    let mut by_month: BTreeMap<String, UsageSlice> = BTreeMap::new();
    for bucket in buckets {
        add_slice(&mut by_month, month_label(bucket.bucket_start), bucket);
    }
    let totals = UsageTotals::of(buckets);
    LifetimeUsage {
        input: totals.input,
        output: totals.output,
        cache_creation: totals.cache_creation,
        cache_read: totals.cache_read,
        cost: totals.cost,
        subscription_cost: totals.subscription_cost,
        ephemeral_cost: totals.ephemeral_cost,
        priced_turns: totals.priced_turns,
        unpriced_turns: totals.unpriced_turns,
        since: buckets.iter().map(|bucket| bucket.bucket_start).min(),
        by_provider: dimension(buckets, Split::Provider),
        by_provider_account: accounts(buckets, &BTreeMap::new(), true),
        by_model: dimension(buckets, Split::Model),
        by_project: projects(buckets),
        by_purpose: dimension(buckets, Split::Purpose),
        by_month: by_month.into_values().rev().collect(),
    }
}

/// Worktrees are split within each project's own buckets, so a path two
/// repositories used in turn counts under each for its own share.
fn projects(buckets: &[UsageBucket]) -> Vec<ProjectUsage> {
    let mut by_project: BTreeMap<&str, Vec<&UsageBucket>> = BTreeMap::new();
    for bucket in buckets {
        by_project.entry(&bucket.project).or_default().push(bucket);
    }
    dimension(buckets, Split::Project)
        .into_iter()
        .map(|usage| ProjectUsage {
            worktrees: by_project
                .get(usage.label.as_str())
                .map(|buckets| dimension(buckets.iter().copied(), Split::Worktree))
                .unwrap_or_default(),
            usage,
        })
        .collect()
}

fn dimension<'a>(
    buckets: impl IntoIterator<Item = &'a UsageBucket>,
    split: Split,
) -> Vec<UsageSlice> {
    let mut rows = BTreeMap::new();
    for bucket in buckets {
        if let Some(key) = split.label(bucket) {
            *rows.entry(key).or_insert_with_key(|label| UsageSlice {
                label: label.clone(),
                project: matches!(split, Split::Worktree).then(|| bucket.project.clone()),
                ..UsageSlice::default()
            }) += bucket;
        }
    }
    ranked(rows)
}

fn series(
    buckets: &[UsageBucket],
    tz: &TimeZone,
    step: Step,
    split: Split,
    kept: BTreeSet<&str>,
    groups: &BTreeMap<String, String>,
    no_account: bool,
) -> Result<Series, SessionError> {
    let mut points = BTreeMap::new();
    for bucket in buckets {
        let start = step.start(bucket.bucket_start, tz).map_err(|error| {
            SessionError::CorruptDatabaseValue {
                field: "usage_ledger.bucket_start",
                reason: error.to_string(),
            }
        })?;
        let start = start.timestamp().as_second();
        let point = points.entry(start).or_insert_with(|| SeriesPoint {
            start,
            parts: BTreeMap::new(),
            other: None,
        });
        if matches!(split, Split::TokenType) {
            for (key, tokens) in [
                ("input", bucket.input),
                ("output", bucket.output),
                ("cache_creation", bucket.cache_creation),
                ("cache_read", bucket.cache_read),
            ] {
                point.parts.entry(key.to_owned()).or_default().tokens += tokens;
            }
        } else {
            let label = match split {
                Split::ProviderAccount => account_label(bucket, groups, no_account),
                _ => split.grouped_label(bucket, groups),
            };
            let part = match label {
                Some(key) if kept.contains(key.as_str()) => point.parts.entry(key).or_default(),
                None => point.parts.entry(String::new()).or_default(),
                Some(_) => point.other.get_or_insert_default(),
            };
            *part += bucket;
        }
    }
    Ok(Series {
        step,
        split,
        points: points.into_values().collect(),
    })
}

fn add_slice(slices: &mut BTreeMap<String, UsageSlice>, label: String, bucket: &UsageBucket) {
    *slices.entry(label.clone()).or_insert_with(|| UsageSlice {
        label,
        ..UsageSlice::default()
    }) += bucket;
}

impl UsageBucket {
    fn add_cost(&self, billed: &mut f64, covered: &mut f64) {
        *(if self.subscription { covered } else { billed }) += self.cost;
    }

    fn tokens(&self) -> u64 {
        self.input + self.output + self.cache_creation + self.cache_read
    }
    fn turns(&self) -> u64 {
        self.priced_turns + self.unpriced_turns
    }
}

impl AddAssign<&UsageBucket> for UsageSlice {
    fn add_assign(&mut self, bucket: &UsageBucket) {
        bucket.add_cost(&mut self.cost, &mut self.subscription_cost);
        self.input += bucket.input;
        self.output += bucket.output;
        self.cache_creation += bucket.cache_creation;
        self.cache_read += bucket.cache_read;
        self.tokens += bucket.tokens();
        self.turns += bucket.turns();
    }
}

impl AddAssign<&UsageBucket> for Part {
    fn add_assign(&mut self, bucket: &UsageBucket) {
        bucket.add_cost(&mut self.cost, &mut self.subscription_cost);
        self.tokens += bucket.tokens();
        self.turns += bucket.turns();
    }
}

impl AddAssign<&UsageSlice> for UsageSlice {
    fn add_assign(&mut self, row: &UsageSlice) {
        self.cost += row.cost;
        self.subscription_cost += row.subscription_cost;
        self.input += row.input;
        self.output += row.output;
        self.cache_creation += row.cache_creation;
        self.cache_read += row.cache_read;
        self.tokens += row.tokens;
        self.turns += row.turns;
    }
}

/// Dearest first: a spend breakdown is read to find where the money went. Both
/// payers rank together, or a subscription-only ledger would come back in
/// alphabetical order with every row tied at zero.
fn ranked(slices: BTreeMap<String, UsageSlice>) -> Vec<UsageSlice> {
    let mut slices: Vec<UsageSlice> = slices.into_values().collect();
    slices.sort_by(|left, right| {
        right
            .priced()
            .partial_cmp(&left.priced())
            .unwrap_or(Ordering::Equal)
            .then_with(|| right.tokens.cmp(&left.tokens))
            .then_with(|| left.label.cmp(&right.label))
    });
    slices
}

fn month_label(bucket_start: i64) -> String {
    Timestamp::from_second(bucket_start).map_or_else(
        |_| bucket_start.to_string(),
        |timestamp| {
            timestamp
                .to_zoned_datetime(TimeZone::system())
                .strftime(MONTH_FORMAT)
                .to_string()
        },
    )
}

#[cfg(test)]
mod tests {
    use super::{
        ACCOUNT_SEPARATOR, BUCKET_SECONDS, LedgerPurpose, MAX_KEYS, SessionAmounts, Split, Step,
        TurnUsage, UsageFilters, UsageLedger, UsageQuery, UsageReport, UsageReportError,
        bucket_for,
    };
    use crate::StateDir;
    use crate::checkout::fixture::{canonical_tempdir, linked_pair};
    use crate::endpoint_usage::{EndpointOwner, UNGROUPED, UsageClass};
    use crate::sessions::{ProjectUsageRelocation, Session, SessionDatabase, StoredTokenUsage};
    use jiff::{Timestamp, tz::TimeZone};
    use rusqlite::params;
    use serde_json::Value;
    use std::error::Error;
    use std::fs;
    use std::path::{Path, PathBuf};
    use tempfile::TempDir;
    use test_case::test_case;

    const PROVIDER: &str = "anthropic";
    const OTHER_PROVIDER: &str = "openrouter";
    const MODEL: &str = "claude-opus-4";
    const OTHER_MODEL: &str = "claude-haiku-4";
    #[cfg(not(windows))]
    const CWD: &str = "/repo";
    #[cfg(windows)]
    const CWD: &str = r"C:\repo";
    #[cfg(not(windows))]
    const RELOCATED_CWD: &str = "/relocated";
    #[cfg(windows)]
    const RELOCATED_CWD: &str = r"C:\relocated";
    const HOUR: u64 = BUCKET_SECONDS;
    /// What [`turn`] spends: 40 cached reads out of 10 + 30 + 40 prompt tokens.
    const TURN_HIT_RATE: f64 = 0.5;
    const PROVIDER_FOLDS_MODELS: &str =
        "a provider row is every model it served, dearest provider first";
    const RATE_EXCLUDES_OUTPUT: &str = "only prompt tokens were ever cacheable";
    const SURVIVES_DELETE: &str = "spend must outlive the session that produced it";
    const EPHEMERAL_PERSISTS: &str = "an ephemeral run spends real money and must record it";
    const NO_VOLATILE_LEDGER: &str = "the ledger belongs to the persistent root";
    const UNPRICED_COUNTED: &str = "an unpriced turn must be counted, not dropped";
    const PURPOSE_SEPARATES: &str =
        "spend Caudra makes on its own must stay tellable from the chat";
    const PERSONAL_PROVIDER_ACCOUNT: &str = "personal";
    const WORK_PROVIDER_ACCOUNT: &str = "work";
    const PROVIDER_ACCOUNT_SEPARATES: &str = "two accounts of one provider must keep separate rows";
    const NO_ACCOUNT_ROWS: &str = "each provider's spend with no account recorded must have a row of its own, and an endpoint's none";
    const NO_ACCOUNT_SERIES: &str =
        "the account series must key spend with no account recorded as the breakdown rows it";
    /// The series key of spend no account row takes in.
    const NO_ACCOUNT_KEY: &str = "";
    const REPORT_COST: f64 = 0.25;
    const BERLIN: &str = "Europe/Berlin";
    const SLASH_MODEL: &str = "vendor/model";
    const NESTED: &str = "src";
    const STATE_DIR: &str = "state";
    const REMOVED_WORKTREE_PLACE: &str =
        "a session in a removed worktree must be filtered and named where its spend was recorded";
    const SIBLINGS_LISTED: &str =
        "a report lists every place with usage, whichever project or worktree it is filtered to";
    const REUSED_PATH_PROJECT: &str = "/elsewhere/other-repository";
    const REUSED_PATH_SPLITS: &str =
        "a path two repositories used in turn must count under each project for its own share";
    const PLACES_FOLD: &str = "every directory of a checkout must fold into one worktree, and every checkout into its project";
    const OWNED: &str = "ninfer";
    const LOOSE: &str = "remote";
    const ENDPOINTS_NEST: &str =
        "each endpoint's row must sit under its provider's, or under the ungrouped row";
    const PROVIDER_TAKES_IN: &str = "a provider's spend must include its endpoints'";
    const SERIES_NESTS: &str = "a provider split must count an endpoint under its provider";
    const ACCOUNT: &str = "work";
    const UNNESTED: &str =
        "a report without owners must list and filter each endpoint as its own provider";
    const ACCOUNTS_NEST: &str =
        "an endpoint's spend on an account must count under its provider's account";

    #[test_case(Step::Day, "2026-03-29T21:00Z", "2026-03-28T23:00Z" ; "dst_sunday")]
    #[test_case(Step::Day, "2026-03-29T22:00Z", "2026-03-29T22:00Z" ; "dst_monday")]
    #[test_case(Step::Week, "2026-03-29T21:00Z", "2026-03-22T23:00Z" ; "week_crosses_dst")]
    #[test_case(Step::Week, "2026-03-29T23:00Z", "2026-03-29T22:00Z" ; "week_starts_monday")]
    #[test_case(Step::Month, "2026-03-31T23:00Z", "2026-03-31T22:00Z" ; "local_month")]
    #[test_case(Step::Hour, "2026-10-25T01:00Z", "2026-10-25T01:00Z" ; "repeated_hour")]
    fn report_bucket_starts(step: Step, when: &str, expected: &str) -> Result<(), jiff::Error> {
        assert_eq!(
            step.start(
                when.parse::<Timestamp>()?.as_second(),
                &TimeZone::get(BERLIN)?
            )?
            .timestamp(),
            expected.parse::<Timestamp>()?
        );
        Ok(())
    }

    #[test_case(Split::Provider ; "provider")]
    #[test_case(Split::ProviderAccount ; "provider_account")]
    #[test_case(Split::Model ; "model")]
    #[test_case(Split::Project ; "project")]
    #[test_case(Split::Worktree ; "worktree")]
    #[test_case(Split::Purpose ; "purpose")]
    fn report_filters_both_periods_and_since(split: Split) -> Result<(), UsageReportError> {
        let (_temp, dir) = state_dir();
        let ledger = ledger(&dir);
        let kept = TurnUsage {
            provider_account: WORK_PROVIDER_ACCOUNT.into(),
            ..turn(SLASH_MODEL, Some(REPORT_COST))
        };
        let mut excluded = kept.clone();
        let mut filters = UsageFilters::default();
        match split {
            Split::Provider => {
                filters.provider = Some(PROVIDER.into());
                excluded.provider = OTHER_PROVIDER.into();
            }
            Split::ProviderAccount => {
                filters.provider_account = Some((PROVIDER.into(), WORK_PROVIDER_ACCOUNT.into()));
                ledger.record_at(
                    &TurnUsage {
                        provider_account: PERSONAL_PROVIDER_ACCOUNT.into(),
                        ..kept.clone()
                    },
                    0,
                )?;
                excluded.provider = OTHER_PROVIDER.into();
            }
            Split::Model => {
                filters.model = Some((PROVIDER.into(), SLASH_MODEL.into()));
                ledger.record_at(
                    &TurnUsage {
                        model: OTHER_MODEL.into(),
                        ..kept.clone()
                    },
                    0,
                )?;
                excluded.provider = OTHER_PROVIDER.into();
            }
            Split::Project => {
                filters.project = Some(CWD.into());
                excluded.cwd = RELOCATED_CWD.into();
            }
            Split::Worktree => {
                filters.worktree = Some(CWD.into());
                excluded.cwd = RELOCATED_CWD.into();
            }
            Split::Purpose => {
                filters.purpose = Some(LedgerPurpose::Chat.storage_name().into());
                excluded.purpose = LedgerPurpose::Goal;
            }
            Split::TokenType => return Ok(()),
        }
        for at in [0, HOUR * 2, HOUR * 3] {
            ledger.record_at(&excluded, at)?;
        }
        for at in [HOUR, HOUR * 2, HOUR * 3, HOUR * 4] {
            ledger.record_at(&kept, at)?;
        }
        let (report, _) = UsageReport::read(
            Some(&ledger.database),
            &UsageQuery {
                from: Some((HOUR * 3) as i64),
                to: (HOUR * 4) as i64,
                filters,
            },
            &TimeZone::UTC,
            Step::Hour,
            split,
            None,
            false,
        )?;
        assert_eq!(report.since, Some(HOUR as i64));
        assert_eq!(report.totals.cost, REPORT_COST);
        assert_eq!(report.previous.map(|totals| totals.cost), Some(REPORT_COST));
        assert_eq!(report.series.points[0].start, (HOUR * 3) as i64);
        assert_eq!(report.breakdowns.model.rows[0].output, kept.output);
        Ok(())
    }

    #[test_case(Split::Model ; "global_top_keys")]
    #[test_case(Split::TokenType ; "token_parts")]
    fn report_caps_keys_without_losing_usage(split: Split) -> Result<(), UsageReportError> {
        let (_temp, dir) = state_dir();
        let ledger = ledger(&dir);
        for n in 0..=MAX_KEYS {
            ledger.record_at(&turn(&format!("{n:02}"), Some(REPORT_COST)), 0)?;
        }
        let last = format!("{MAX_KEYS:02}");
        ledger.record_at(&turn(&last, Some(REPORT_COST)), HOUR)?;
        let (report, _) = UsageReport::read(
            Some(&ledger.database),
            &UsageQuery {
                from: None,
                to: (HOUR * 2) as i64,
                filters: UsageFilters::default(),
            },
            &TimeZone::UTC,
            Step::Hour,
            split,
            None,
            false,
        )?;
        let breakdown = report.breakdowns.model;
        assert_eq!(breakdown.rows.len(), MAX_KEYS);
        assert_eq!(breakdown.rows[0].label, format!("{PROVIDER}/{last}"));
        assert_eq!(
            breakdown.other.map(|s| (s.cost, s.label)),
            Some((REPORT_COST, String::new()))
        );
        assert!(report.previous.is_none());
        let points = report.series.points;
        if matches!(report.series.split, Split::Model) {
            assert_eq!(points[0].parts.len(), MAX_KEYS);
            assert_eq!(points[0].other.as_ref().map(|p| p.cost), Some(REPORT_COST));
            assert!(points[1].other.is_none());
        } else {
            let sample = turn(&last, None);
            for (key, tokens) in [
                ("input", sample.input),
                ("output", sample.output),
                ("cache_creation", sample.cache_creation),
                ("cache_read", sample.cache_read),
            ] {
                let part = &points[1].parts[key];
                assert_eq!(
                    (part.tokens, part.turns, part.cost, part.subscription_cost),
                    (tokens, 0, 0.0, 0.0)
                );
            }
        }
        Ok(())
    }

    #[test_case(Some(REPORT_COST), None ; "billed")]
    #[test_case(Some(REPORT_COST), Some(REPORT_COST) ; "mixed")]
    #[test_case(None, Some(REPORT_COST) ; "covered")]
    #[test_case(None, None ; "legacy_unpriced")]
    #[test_case(Some(0.0), Some(REPORT_COST) ; "free_and_covered")]
    fn session_usage_rank_and_detail_use_only_model_rows(
        cost: Option<f64>,
        subscription_cost: Option<f64>,
    ) -> Result<(), Box<dyn Error>> {
        let (_temp, dir) = state_dir();
        let db = SessionDatabase::open_state(&dir)?;
        let usage = StoredTokenUsage {
            input: 10,
            output: 20,
            cache_creation: 30,
            cache_read: 40,
            cost,
            subscription_cost,
            ..Default::default()
        };
        let mut ids = Vec::new();
        for cwd in [CWD, CWD, RELOCATED_CWD] {
            let mut s: Session<Value, Value, Value> = Session::new(MODEL, cwd);
            s.add_model_usage(MODEL, LedgerPurpose::Chat, usage);
            s.add_model_usage(OTHER_MODEL, LedgerPurpose::Goal, usage);
            s.save(&dir)?;
            if cwd == CWD {
                ids.push(s.id);
            }
        }
        db.connection()
            .execute("UPDATE sessions SET updated_at = ?1", [HOUR as i64])?;
        ids.sort();
        let rows =
            db.session_usage_ranking(Some(HOUR as i64), (HOUR + 1) as i64, Some(CWD), None, 1)?;
        let mut total = usage;
        total += usage;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].session.id, ids[0]);
        assert_eq!(rows[0].totals, SessionAmounts::from(total));
        let (detail, _) = db
            .session_usage(ids[0])?
            .ok_or("seeded session is missing")?;
        assert_eq!(detail.totals, rows[0].totals);
        assert_eq!(detail.by_model.len(), 2);
        assert_eq!(detail.by_purpose.len(), 2);
        assert!(
            detail
                .by_purpose
                .iter()
                .all(|s| s.amounts == SessionAmounts::from(usage))
        );
        assert!(
            db.session_usage_ranking(None, HOUR as i64, None, None, 1)?
                .is_empty()
        );
        Ok(())
    }

    #[test_case(1 ; "below_cap")]
    #[test_case(MAX_KEYS + 1 ; "above_cap")]
    fn unnamed_provider_accounts_keep_a_separate_series_part(
        named: usize,
    ) -> Result<(), UsageReportError> {
        let (_temp, dir) = state_dir();
        let ledger = ledger(&dir);
        let unnamed = turn(MODEL, Some(REPORT_COST));
        ledger.record_at(&unnamed, 0)?;
        for index in 0..named {
            ledger.record_at(
                &TurnUsage {
                    provider_account: index.to_string(),
                    ..unnamed.clone()
                },
                0,
            )?;
        }
        let (report, _) = UsageReport::read(
            Some(&ledger.database),
            &UsageQuery {
                from: None,
                to: HOUR as i64,
                filters: UsageFilters::default(),
            },
            &TimeZone::UTC,
            Step::Hour,
            Split::ProviderAccount,
            None,
            false,
        )?;
        let point = &report.series.points[0];
        assert_eq!(point.parts[""].cost, REPORT_COST);
        assert_eq!(
            point.other.as_ref().map(|part| part.cost),
            (named > MAX_KEYS).then_some(REPORT_COST)
        );
        let provider_accounts = report.breakdowns.provider_account;
        assert!(
            provider_accounts
                .rows
                .iter()
                .all(|row| !row.label.is_empty())
        );
        assert_eq!(
            provider_accounts.other.map(|row| row.cost),
            (named > MAX_KEYS).then_some(REPORT_COST)
        );
        Ok(())
    }

    #[test_case(true ; "models")]
    #[test_case(false ; "purposes")]
    fn session_slices_rank_spend_then_tokens_then_label(
        models: bool,
    ) -> Result<(), Box<dyn Error>> {
        let (_temp, dir) = state_dir();
        let mut session: Session<Value, Value, Value> = Session::new(MODEL, CWD);
        for (purpose, input, cost, subscription_cost) in [
            (LedgerPurpose::Chat, 10, None, None),
            (LedgerPurpose::Goal, 1, None, Some(REPORT_COST)),
            (LedgerPurpose::Btw, 2, Some(REPORT_COST), None),
            (LedgerPurpose::Title, 1, Some(REPORT_COST), None),
        ] {
            session.add_model_usage(
                purpose.storage_name(),
                purpose,
                StoredTokenUsage {
                    input,
                    cost,
                    subscription_cost,
                    ..Default::default()
                },
            );
        }
        session.save(&dir)?;
        let (detail, _) = SessionDatabase::open_read_only(&dir)?
            .session_usage(session.id)?
            .ok_or("seeded session is missing")?;
        let slices = if models {
            detail.by_model
        } else {
            detail.by_purpose
        };
        assert_eq!(
            slices
                .iter()
                .map(|row| row.label.as_str())
                .collect::<Vec<_>>(),
            [
                LedgerPurpose::Btw,
                LedgerPurpose::Goal,
                LedgerPurpose::Title,
                LedgerPurpose::Chat
            ]
            .map(LedgerPurpose::storage_name)
        );
        Ok(())
    }

    fn turn(model: &str, cost: Option<f64>) -> TurnUsage {
        subscription_turn(model, cost, false)
    }

    fn subscription_turn(model: &str, cost: Option<f64>, subscription: bool) -> TurnUsage {
        TurnUsage {
            provider: PROVIDER.into(),
            provider_account: String::new(),
            model: model.into(),
            cwd: CWD.into(),
            purpose: LedgerPurpose::Chat,
            input: 10,
            output: 20,
            cache_creation: 30,
            cache_read: 40,
            cost,
            subscription,
        }
    }

    fn ledger(dir: &StateDir) -> UsageLedger {
        UsageLedger::open(dir).unwrap()
    }

    /// Counts [`OWNED`]'s spend under [`PROVIDER`], and every other
    /// endpoint's under none.
    fn owner(class: UsageClass, name: &str) -> Option<String> {
        (class == UsageClass::Decisions && name == OWNED).then(|| PROVIDER.to_owned())
    }

    /// One chat turn of [`PROVIDER`], and one decision call each of
    /// [`OWNED`] and [`LOOSE`], at hour 0.
    fn record_endpoints(ledger: &UsageLedger) {
        ledger
            .record_at(&turn(MODEL, Some(REPORT_COST)), 0)
            .unwrap();
        for name in [OWNED, LOOSE] {
            ledger
                .record_at(
                    &TurnUsage {
                        provider: UsageClass::Decisions.usage_provider(name),
                        purpose: LedgerPurpose::Decision,
                        ..turn(MODEL, Some(REPORT_COST))
                    },
                    0,
                )
                .unwrap();
        }
    }

    fn report(ledger: &UsageLedger, filters: UsageFilters) -> UsageReport {
        report_by(ledger, filters, Some(&owner))
    }

    fn report_by(
        ledger: &UsageLedger,
        filters: UsageFilters,
        owner: Option<EndpointOwner>,
    ) -> UsageReport {
        let query = UsageQuery {
            from: None,
            to: HOUR as i64,
            filters,
        };
        UsageReport::read(
            Some(&ledger.database),
            &query,
            &TimeZone::UTC,
            Step::Hour,
            Split::Provider,
            owner,
            true,
        )
        .unwrap()
        .0
    }

    #[test]
    fn a_report_without_owners_lists_each_endpoint_as_a_row_of_its_own() {
        let (_temp, dir) = state_dir();
        let ledger = ledger(&dir);
        record_endpoints(&ledger);

        let flat = report_by(&ledger, UsageFilters::default(), None);
        let filtered = report_by(
            &ledger,
            UsageFilters {
                provider: Some(PROVIDER.into()),
                ..UsageFilters::default()
            },
            None,
        );

        let rows = &flat.breakdowns.provider.rows;
        assert_eq!(rows.len(), 3, "{UNNESTED}");
        assert!(
            rows.iter().all(|row| row.endpoints.is_empty()),
            "{UNNESTED}"
        );
        assert_eq!(filtered.totals.priced_turns, 1, "{UNNESTED}");
    }

    #[test]
    fn a_report_nests_each_endpoint_under_the_provider_it_counts_under() {
        let (_temp, dir) = state_dir();
        let ledger = ledger(&dir);
        record_endpoints(&ledger);
        let (owned, loose) = (
            UsageClass::Decisions.usage_provider(OWNED),
            UsageClass::Decisions.usage_provider(LOOSE),
        );

        let report = report(&ledger, UsageFilters::default());

        let rows = &report.breakdowns.provider.rows;
        let nested = |label: &str| -> Vec<(String, u64)> {
            let row = rows.iter().find(|row| row.label == label).unwrap();
            row.endpoints
                .iter()
                .map(|endpoint| (endpoint.label.clone(), endpoint.turns))
                .collect()
        };
        assert_eq!(rows.len(), 2, "{ENDPOINTS_NEST}");
        assert_eq!(nested(PROVIDER), [(owned, 1)], "{ENDPOINTS_NEST}");
        assert_eq!(nested(UNGROUPED), [(loose, 1)], "{ENDPOINTS_NEST}");
        let provider = rows.iter().find(|row| row.label == PROVIDER).unwrap();
        assert_eq!(provider.turns, 2, "{PROVIDER_TAKES_IN}");
        assert_eq!(provider.cost, 2.0 * REPORT_COST, "{PROVIDER_TAKES_IN}");
        let parts = &report.series.points[0].parts;
        assert_eq!(
            parts.keys().map(String::as_str).collect::<Vec<_>>(),
            [UNGROUPED, PROVIDER],
            "{SERIES_NESTS}"
        );
        assert_eq!(parts[PROVIDER].turns, 2, "{SERIES_NESTS}");
    }

    #[test_case(PROVIDER, 2 ; "provider_takes_in_its_endpoints")]
    #[test_case(UNGROUPED, 1 ; "ungrouped_endpoints")]
    #[test_case("decisions:ninfer", 1 ; "one_endpoint")]
    fn a_provider_filter_takes_in_its_nested_endpoints(provider: &str, turns: u64) {
        let (_temp, dir) = state_dir();
        let ledger = ledger(&dir);
        record_endpoints(&ledger);

        let report = report(
            &ledger,
            UsageFilters {
                provider: Some(provider.into()),
                ..UsageFilters::default()
            },
        );

        assert_eq!(report.totals.priced_turns, turns, "{PROVIDER_TAKES_IN}");
        assert_eq!(report.since, Some(0));
    }

    /// [`record_endpoints`], with every call on [`ACCOUNT`].
    fn record_account_endpoints(ledger: &UsageLedger) {
        for provider in [
            PROVIDER.to_owned(),
            UsageClass::Decisions.usage_provider(OWNED),
            UsageClass::Decisions.usage_provider(LOOSE),
        ] {
            ledger
                .record_at(
                    &TurnUsage {
                        provider,
                        provider_account: ACCOUNT.into(),
                        ..turn(MODEL, Some(REPORT_COST))
                    },
                    0,
                )
                .unwrap();
        }
    }

    #[test]
    fn an_endpoint_on_an_account_counts_under_its_providers_account() {
        let (_temp, dir) = state_dir();
        let ledger = ledger(&dir);
        record_account_endpoints(&ledger);

        let accounts = report(&ledger, UsageFilters::default())
            .breakdowns
            .provider_account
            .rows
            .into_iter()
            .map(|row| (row.label, row.turns))
            .collect::<Vec<_>>();
        let filtered = report(
            &ledger,
            UsageFilters {
                provider_account: Some((PROVIDER.into(), ACCOUNT.into())),
                ..UsageFilters::default()
            },
        );

        assert_eq!(
            accounts,
            [
                (account_key(PROVIDER, ACCOUNT), 2),
                (
                    account_key(&UsageClass::Decisions.usage_provider(LOOSE), ACCOUNT),
                    1
                ),
            ],
            "{ACCOUNTS_NEST}"
        );
        assert_eq!(filtered.totals.priced_turns, 2, "{ACCOUNTS_NEST}");
    }

    #[test]
    fn lifetime_usage_nests_endpoints_as_a_report_does() {
        let (_temp, dir) = state_dir();
        let ledger = ledger(&dir);
        record_endpoints(&ledger);
        record_account_endpoints(&ledger);
        let mut lifetime = ledger.lifetime().unwrap();

        lifetime.nest_endpoints(&owner);

        let report = report(&ledger, UsageFilters::default());
        assert_eq!(lifetime.by_provider, report.breakdowns.provider.rows);
        assert_eq!(
            lifetime.by_provider_account,
            report.breakdowns.provider_account.rows
        );
    }

    fn state_dir() -> (TempDir, StateDir) {
        let temp = TempDir::new().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        (temp, dir)
    }

    #[test]
    fn turns_in_one_hour_accumulate_into_a_single_row() {
        let (_temp, dir) = state_dir();
        ledger(&dir).record_at(&turn(MODEL, Some(1.5)), 0).unwrap();
        ledger(&dir)
            .record_at(&turn(MODEL, Some(2.5)), HOUR - 1)
            .unwrap();

        let rows = ledger(&dir).buckets(None).unwrap();

        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].input, 20);
        assert_eq!(rows[0].output, 40);
        assert_eq!(rows[0].cost, 4.0);
        assert_eq!(rows[0].priced_turns, 2);
    }

    #[test]
    fn a_later_hour_starts_its_own_row() {
        let (_temp, dir) = state_dir();
        ledger(&dir).record_at(&turn(MODEL, Some(1.0)), 0).unwrap();
        ledger(&dir)
            .record_at(&turn(MODEL, Some(1.0)), HOUR)
            .unwrap();

        assert_eq!(ledger(&dir).buckets(None).unwrap().len(), 2);
    }

    #[test]
    fn each_model_keeps_its_own_row() {
        let (_temp, dir) = state_dir();
        ledger(&dir).record_at(&turn(MODEL, Some(1.0)), 0).unwrap();
        ledger(&dir)
            .record_at(&turn(OTHER_MODEL, Some(1.0)), 0)
            .unwrap();

        let rows = ledger(&dir).buckets(None).unwrap();

        assert_eq!(rows.len(), 2);
        assert_eq!(rows.iter().map(|row| row.cost).sum::<f64>(), 2.0);
    }

    #[test]
    fn each_provider_account_keeps_its_own_row() {
        let (_temp, dir) = state_dir();
        for (provider_account, cost) in [
            (PERSONAL_PROVIDER_ACCOUNT, 1.0),
            (WORK_PROVIDER_ACCOUNT, 2.0),
        ] {
            ledger(&dir)
                .record_at(
                    &TurnUsage {
                        provider_account: provider_account.into(),
                        ..turn(MODEL, Some(cost))
                    },
                    0,
                )
                .unwrap();
        }

        let rows: Vec<(String, f64)> = ledger(&dir)
            .buckets(None)
            .unwrap()
            .into_iter()
            .map(|row| (row.provider_account, row.cost))
            .collect();

        assert_eq!(
            rows,
            [
                (PERSONAL_PROVIDER_ACCOUNT.to_owned(), 1.0),
                (WORK_PROVIDER_ACCOUNT.to_owned(), 2.0)
            ],
            "{PROVIDER_ACCOUNT_SEPARATES}"
        );
    }

    #[test]
    fn the_lifetime_splits_spend_by_provider_account_with_a_row_for_none_recorded() {
        let (_temp, dir) = state_dir();
        for (provider_account, cost) in [
            (PERSONAL_PROVIDER_ACCOUNT, 1.0),
            (WORK_PROVIDER_ACCOUNT, 2.0),
            ("", 4.0),
        ] {
            ledger(&dir)
                .record_at(
                    &TurnUsage {
                        provider_account: provider_account.into(),
                        ..turn(MODEL, Some(cost))
                    },
                    0,
                )
                .unwrap();
        }

        let provider_accounts: Vec<(String, f64)> = ledger(&dir)
            .lifetime()
            .unwrap()
            .by_provider_account
            .into_iter()
            .map(|slice| (slice.label, slice.cost))
            .collect();

        assert_eq!(
            provider_accounts,
            [
                (account_key(PROVIDER, ""), 4.0),
                (account_key(PROVIDER, WORK_PROVIDER_ACCOUNT), 2.0),
                (account_key(PROVIDER, PERSONAL_PROVIDER_ACCOUNT), 1.0)
            ],
            "{PROVIDER_ACCOUNT_SEPARATES}"
        );
    }

    fn account_key(provider: &str, account: &str) -> String {
        format!("{provider}{ACCOUNT_SEPARATOR}{account}")
    }

    #[test_case(true, &[(PROVIDER, WORK_PROVIDER_ACCOUNT, 2), (PROVIDER, "", 1), (OTHER_PROVIDER, "", 1)], 1 ; "with_a_row_per_provider_for_none_recorded")]
    #[test_case(false, &[(PROVIDER, WORK_PROVIDER_ACCOUNT, 2)], 3 ; "without_for_a_client_that_predates_it")]
    fn the_account_breakdown_counts_spend_with_no_account_recorded(
        no_account: bool,
        expected: &[(&str, &str, u64)],
        unkeyed_turns: u64,
    ) {
        let (_temp, dir) = state_dir();
        let ledger = ledger(&dir);
        for (provider, account) in [
            (PROVIDER, WORK_PROVIDER_ACCOUNT),
            (PROVIDER, WORK_PROVIDER_ACCOUNT),
            (PROVIDER, ""),
            (OTHER_PROVIDER, ""),
            (UsageClass::Decisions.usage_provider(LOOSE).as_str(), ""),
        ] {
            ledger
                .record_at(
                    &TurnUsage {
                        provider: provider.into(),
                        provider_account: account.into(),
                        ..turn(MODEL, Some(REPORT_COST))
                    },
                    0,
                )
                .unwrap();
        }

        let (report, _) = UsageReport::read(
            Some(&ledger.database),
            &UsageQuery {
                from: None,
                to: HOUR as i64,
                filters: UsageFilters::default(),
            },
            &TimeZone::UTC,
            Step::Hour,
            Split::ProviderAccount,
            Some(&owner),
            no_account,
        )
        .unwrap();

        let rows: Vec<(String, u64)> = report
            .breakdowns
            .provider_account
            .rows
            .into_iter()
            .map(|row| (row.label, row.turns))
            .collect();
        let expected: Vec<(String, u64)> = expected
            .iter()
            .map(|(provider, account, turns)| (account_key(provider, account), *turns))
            .collect();
        assert_eq!(rows, expected, "{NO_ACCOUNT_ROWS}");
        let [point] = &report.series.points[..] else {
            panic!("one hour of spend is one point: {:?}", report.series.points);
        };
        let mut keys: Vec<(String, u64)> = point
            .parts
            .iter()
            .map(|(key, part)| (key.clone(), part.turns))
            .collect();
        let mut keyed = expected;
        keyed.push((NO_ACCOUNT_KEY.to_owned(), unkeyed_turns));
        keys.sort();
        keyed.sort();
        assert_eq!(keys, keyed, "{NO_ACCOUNT_SERIES}");
        assert!(point.other.is_none(), "{NO_ACCOUNT_SERIES}");
    }

    #[test]
    fn spend_with_no_account_recorded_past_the_cap_counts_under_other_in_the_series() {
        let (_temp, dir) = state_dir();
        let ledger = ledger(&dir);
        for n in 0..=MAX_KEYS {
            ledger
                .record_at(
                    &TurnUsage {
                        provider: format!("{PROVIDER}-{n:02}"),
                        provider_account: String::new(),
                        ..turn(MODEL, Some(REPORT_COST * (MAX_KEYS + 1 - n) as f64))
                    },
                    0,
                )
                .unwrap();
        }

        let (report, _) = UsageReport::read(
            Some(&ledger.database),
            &UsageQuery {
                from: None,
                to: HOUR as i64,
                filters: UsageFilters::default(),
            },
            &TimeZone::UTC,
            Step::Hour,
            Split::ProviderAccount,
            None,
            true,
        )
        .unwrap();

        let capped = account_key(&format!("{PROVIDER}-{MAX_KEYS:02}"), "");
        let breakdown = &report.breakdowns.provider_account;
        assert_eq!(breakdown.rows.len(), MAX_KEYS);
        assert!(breakdown.other_labels.contains(&capped));
        let point = &report.series.points[0];
        assert_eq!(point.parts.len(), MAX_KEYS, "{NO_ACCOUNT_SERIES}");
        assert!(
            !point.parts.contains_key(NO_ACCOUNT_KEY),
            "{NO_ACCOUNT_SERIES}"
        );
        assert!(!point.parts.contains_key(&capped), "{NO_ACCOUNT_SERIES}");
        assert_eq!(point.other.as_ref().map(|other| other.turns), Some(1));
    }

    #[test]
    fn one_model_in_one_hour_still_splits_by_purpose() {
        let (_temp, dir) = state_dir();
        ledger(&dir).record_at(&turn(MODEL, Some(1.0)), 0).unwrap();
        ledger(&dir)
            .record_at(
                &TurnUsage {
                    purpose: LedgerPurpose::Goal,
                    ..turn(MODEL, Some(4.0))
                },
                0,
            )
            .unwrap();

        let rows = ledger(&dir).buckets(None).unwrap();

        assert_eq!(rows.len(), 2, "{PURPOSE_SEPARATES}");
        let goal = rows
            .iter()
            .find(|row| row.purpose == LedgerPurpose::Goal.storage_name())
            .expect(PURPOSE_SEPARATES);
        assert_eq!(goal.cost, 4.0, "{PURPOSE_SEPARATES}");
    }

    #[test_case(LedgerPurpose::Chat ; "chat")]
    #[test_case(LedgerPurpose::Goal ; "goal")]
    #[test_case(LedgerPurpose::Compaction ; "compaction")]
    #[test_case(LedgerPurpose::Title ; "title")]
    #[test_case(LedgerPurpose::Btw ; "btw")]
    #[test_case(LedgerPurpose::Incognito ; "incognito")]
    #[test_case(LedgerPurpose::Extract ; "extract")]
    #[test_case(LedgerPurpose::ChangeRequest ; "change_request")]
    #[test_case(LedgerPurpose::ToolJsonRepair ; "tool_json_repair")]
    #[test_case(LedgerPurpose::Decision ; "decision")]
    #[test_case(LedgerPurpose::Embedding ; "embedding")]
    #[test_case(LedgerPurpose::Image ; "image")]
    #[test_case(LedgerPurpose::Memory ; "memory")]
    #[test_case(LedgerPurpose::Autopilot ; "autopilot")]
    #[test_case(LedgerPurpose::CacheWarm ; "cache_warm")]
    #[test_case(LedgerPurpose::Learning ; "learning")]
    #[test_case(LedgerPurpose::Browser ; "browser")]
    #[test_case(LedgerPurpose::Computer ; "computer")]
    #[test_case(LedgerPurpose::App ; "app")]
    #[test_case(LedgerPurpose::Structured ; "structured")]
    fn a_purpose_round_trips_through_the_ledger(purpose: LedgerPurpose) {
        let (_temp, dir) = state_dir();
        ledger(&dir)
            .record_at(
                &TurnUsage {
                    purpose,
                    ..turn(MODEL, Some(1.0))
                },
                0,
            )
            .unwrap();

        let rows = ledger(&dir).buckets(None).unwrap();

        assert_eq!(rows[0].purpose, purpose.storage_name());
        assert_eq!(
            LedgerPurpose::from_storage_name(&rows[0].purpose),
            Some(purpose)
        );
    }

    #[test]
    fn a_lifetime_summary_ranks_purposes_by_cost() {
        let (_temp, dir) = state_dir();
        let ledger = ledger(&dir);
        ledger.record_at(&turn(MODEL, Some(1.0)), 0).unwrap();
        ledger
            .record_at(
                &TurnUsage {
                    purpose: LedgerPurpose::Goal,
                    ..turn(MODEL, Some(6.0))
                },
                0,
            )
            .unwrap();

        let lifetime = ledger.lifetime().unwrap();

        assert_eq!(
            lifetime
                .by_purpose
                .iter()
                .map(|slice| slice.label.as_str())
                .collect::<Vec<_>>(),
            [
                LedgerPurpose::Goal.storage_name(),
                LedgerPurpose::Chat.storage_name()
            ],
            "{PURPOSE_SEPARATES}"
        );
        assert_eq!(lifetime.by_purpose[0].cost, 6.0);
    }

    const PAYERS_SEPARATE: &str = "a plan's price must never reach the billed total";
    const RANK_BY_WORTH: &str =
        "a subscription-only ledger must rank by what the work was worth, not alphabetically";

    #[test]
    fn a_lifetime_summary_keeps_the_two_payers_apart() {
        let (_temp, dir) = state_dir();
        let ledger = ledger(&dir);
        ledger.record_at(&turn(MODEL, Some(1.0)), 0).unwrap();
        ledger
            .record_at(&subscription_turn(MODEL, Some(6.0), true), 0)
            .unwrap();

        let lifetime = ledger.lifetime().unwrap();

        assert_eq!(lifetime.cost, 1.0, "{PAYERS_SEPARATE}");
        assert_eq!(lifetime.subscription_cost, 6.0, "{PAYERS_SEPARATE}");
        assert_eq!(lifetime.priced_turns, 2);
    }

    /// `ranked` sorted on billed spend alone, which left every row of a
    /// subscription-only ledger tied at zero and ordered by label.
    #[test]
    fn a_breakdown_ranks_subscription_spend_by_size() {
        let (_temp, dir) = state_dir();
        let ledger = ledger(&dir);
        ledger
            .record_at(&subscription_turn("a-cheap-model", Some(1.0), true), 0)
            .unwrap();
        ledger
            .record_at(&subscription_turn("z-dear-model", Some(9.0), true), 0)
            .unwrap();

        let lifetime = ledger.lifetime().unwrap();

        assert_eq!(
            lifetime.by_model[0].label,
            format!("{PROVIDER}/z-dear-model"),
            "{RANK_BY_WORTH}"
        );
        assert_eq!(lifetime.by_model[0].subscription_cost, 9.0);
        assert_eq!(lifetime.by_model[0].cost, 0.0, "{PAYERS_SEPARATE}");
    }

    /// Same bucket key but for the payer, so the two must not collapse into one
    /// row that reports the plan's price as money owed.
    #[test]
    fn the_payer_splits_an_otherwise_identical_bucket() {
        let (_temp, dir) = state_dir();
        let ledger = ledger(&dir);
        ledger
            .record_at(&subscription_turn(MODEL, Some(2.0), false), 0)
            .unwrap();
        ledger
            .record_at(&subscription_turn(MODEL, Some(5.0), true), 0)
            .unwrap();

        let rows = ledger.buckets(None).unwrap();

        assert_eq!(rows.len(), 2, "{PAYERS_SEPARATE}");
        let billed = rows.iter().find(|row| !row.subscription).unwrap();
        let covered = rows.iter().find(|row| row.subscription).unwrap();
        assert_eq!(billed.cost, 2.0);
        assert_eq!(covered.cost, 5.0);
    }

    #[test]
    fn an_unpriced_turn_is_counted_rather_than_priced_at_zero() {
        let (_temp, dir) = state_dir();
        ledger(&dir).record_at(&turn(MODEL, Some(3.0)), 0).unwrap();
        ledger(&dir).record_at(&turn(MODEL, None), 0).unwrap();

        let rows = ledger(&dir).buckets(None).unwrap();

        assert_eq!(rows[0].cost, 3.0, "{UNPRICED_COUNTED}");
        assert_eq!(rows[0].priced_turns, 1, "{UNPRICED_COUNTED}");
        assert_eq!(rows[0].unpriced_turns, 1, "{UNPRICED_COUNTED}");
        assert_eq!(rows[0].input, 20, "{UNPRICED_COUNTED}");
    }

    #[test]
    fn since_filters_older_buckets_out() {
        let (_temp, dir) = state_dir();
        ledger(&dir).record_at(&turn(MODEL, Some(1.0)), 0).unwrap();
        ledger(&dir)
            .record_at(&turn(MODEL, Some(1.0)), HOUR * 2)
            .unwrap();

        let rows = ledger(&dir).buckets(Some(bucket_for(HOUR * 2))).unwrap();

        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].bucket_start, bucket_for(HOUR * 2));
    }

    #[test]
    fn pruning_drops_only_buckets_before_the_cutoff() {
        let (_temp, dir) = state_dir();
        ledger(&dir).record_at(&turn(MODEL, Some(1.0)), 0).unwrap();
        ledger(&dir)
            .record_at(&turn(MODEL, Some(1.0)), HOUR * 2)
            .unwrap();

        assert_eq!(ledger(&dir).prune_before(bucket_for(HOUR * 2)).unwrap(), 1);
        assert_eq!(ledger(&dir).buckets(None).unwrap().len(), 1);
    }

    #[test]
    fn an_ephemeral_run_records_spend_in_the_persistent_root() {
        let temp = TempDir::new().unwrap();
        let persistent = temp.path().join("persistent");
        let volatile = temp.path().join("volatile");
        std::fs::create_dir_all(&persistent).unwrap();
        std::fs::create_dir_all(&volatile).unwrap();
        let dir = StateDir::split(volatile.clone(), persistent.clone());

        ledger(&dir).record_at(&turn(MODEL, Some(1.0)), 0).unwrap();

        let rows = ledger(&dir).buckets(None).unwrap();
        assert_eq!(rows.len(), 1, "{EPHEMERAL_PERSISTS}");
        assert!(rows[0].ephemeral, "{EPHEMERAL_PERSISTS}");
        assert!(
            !volatile.join(crate::sessions::SESSIONS_DB_FILE).exists(),
            "{NO_VOLATILE_LEDGER}"
        );
        assert!(
            ledger(&StateDir::from_path(persistent))
                .buckets(None)
                .unwrap()
                .len()
                == 1,
            "{EPHEMERAL_PERSISTS}"
        );
    }

    #[test]
    fn a_lifetime_summary_ranks_models_and_projects_by_cost() {
        let (_temp, dir) = state_dir();
        let ledger = ledger(&dir);
        ledger.record_at(&turn(MODEL, Some(9.0)), 0).unwrap();
        ledger
            .record_at(
                &TurnUsage {
                    cwd: "/other".into(),
                    ..turn(OTHER_MODEL, Some(1.0))
                },
                0,
            )
            .unwrap();

        let lifetime = ledger.lifetime().unwrap();

        assert_eq!(lifetime.cost, 10.0);
        assert_eq!(lifetime.turns(), 2);
        assert_eq!(lifetime.by_model[0].label, format!("{PROVIDER}/{MODEL}"));
        assert_eq!(lifetime.by_project[0].usage.label, CWD);
        assert_eq!(lifetime.since, Some(0));
    }

    /// The model fold splits what the provider fold joins: two models of one
    /// provider are one provider row, and one model name under two providers is
    /// still two.
    #[test]
    fn a_lifetime_summary_folds_every_model_of_a_provider_into_one_row() {
        let (_temp, dir) = state_dir();
        let ledger = ledger(&dir);
        ledger.record_at(&turn(MODEL, Some(9.0)), 0).unwrap();
        ledger.record_at(&turn(OTHER_MODEL, Some(1.0)), 0).unwrap();
        ledger
            .record_at(
                &TurnUsage {
                    provider: OTHER_PROVIDER.into(),
                    ..turn(MODEL, Some(4.0))
                },
                0,
            )
            .unwrap();

        let lifetime = ledger.lifetime().unwrap();

        let providers: Vec<(&str, f64)> = lifetime
            .by_provider
            .iter()
            .map(|slice| (slice.label.as_str(), slice.cost))
            .collect();
        assert_eq!(
            providers,
            [(PROVIDER, 10.0), (OTHER_PROVIDER, 4.0)],
            "{PROVIDER_FOLDS_MODELS}"
        );
        assert_eq!(lifetime.by_model.len(), 3, "{PROVIDER_FOLDS_MODELS}");
    }

    /// `tokens` counts output, which was never cacheable, so a slice that
    /// scored itself from that total would understate every rate.
    #[test]
    fn a_slice_scores_its_cache_over_prompt_tokens_only() {
        let (_temp, dir) = state_dir();
        ledger(&dir).record_at(&turn(MODEL, Some(1.0)), 0).unwrap();

        let lifetime = ledger(&dir).lifetime().unwrap();

        assert_eq!(
            lifetime.by_provider[0].cache_hit_rate(),
            Some(TURN_HIT_RATE),
            "{RATE_EXCLUDES_OUTPUT}"
        );
        assert_eq!(
            lifetime.by_model[0].cache_hit_rate(),
            Some(TURN_HIT_RATE),
            "{RATE_EXCLUDES_OUTPUT}"
        );
        assert_eq!(
            lifetime.cache_hit_rate(),
            Some(TURN_HIT_RATE),
            "{RATE_EXCLUDES_OUTPUT}"
        );
    }

    #[test]
    fn a_lifetime_summary_keeps_unpriced_and_ephemeral_spend_visible() {
        let temp = TempDir::new().unwrap();
        let persistent = temp.path().join("persistent");
        let volatile = temp.path().join("volatile");
        std::fs::create_dir_all(&persistent).unwrap();
        std::fs::create_dir_all(&volatile).unwrap();
        let ephemeral = ledger(&StateDir::split(volatile, persistent.clone()));
        ephemeral.record_at(&turn(MODEL, Some(2.0)), 0).unwrap();
        ephemeral.record_at(&turn(MODEL, None), 0).unwrap();

        let lifetime = ledger(&StateDir::from_path(persistent)).lifetime().unwrap();

        assert_eq!(lifetime.cost, 2.0);
        assert_eq!(lifetime.ephemeral_cost, 2.0, "{EPHEMERAL_PERSISTS}");
        assert_eq!(lifetime.unpriced_turns, 1, "{UNPRICED_COUNTED}");
    }

    #[test]
    fn an_empty_ledger_summarizes_as_empty_rather_than_as_zero_spend() {
        let (_temp, dir) = state_dir();
        assert!(ledger(&dir).lifetime().unwrap().is_empty());
    }

    #[test]
    fn relocating_forgotten_and_ephemeral_usage_changes_only_project_reporting() {
        let (_temp, dir) = state_dir();
        let mut session: Session<Value, Value, Value> = Session::new(MODEL, CWD);
        session.save(&dir).unwrap();
        let mut persistent = ledger(&dir);
        persistent.record_at(&turn(MODEL, Some(7.0)), 0).unwrap();
        Session::<Value, Value, Value>::delete(session.id, &dir).unwrap();
        let ephemeral = ledger(&StateDir::split(
            dir.path().join("volatile"),
            dir.path().to_path_buf(),
        ));
        ephemeral
            .record_at(
                &TurnUsage {
                    purpose: LedgerPurpose::Goal,
                    ..subscription_turn(OTHER_MODEL, Some(2.5), true)
                },
                HOUR,
            )
            .unwrap();
        ephemeral.record_at(&turn(MODEL, None), 0).unwrap();
        persistent
            .record_at(
                &TurnUsage {
                    cwd: RELOCATED_CWD.into(),
                    ..turn(MODEL, Some(1.5))
                },
                0,
            )
            .unwrap();

        let mut before = persistent.lifetime().unwrap();
        assert!(
            persistent
                .database
                .persisted_session_ids()
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            persistent
                .database
                .relocate_project_usage(CWD, RELOCATED_CWD)
                .unwrap(),
            ProjectUsageRelocation {
                buckets_moved: 3,
                buckets_merged: 1,
                ..ProjectUsageRelocation::default()
            }
        );
        let mut after = persistent.lifetime().unwrap();
        assert_eq!(after.by_project.len(), 1);
        let project = &after.by_project[0].usage;
        assert_eq!(project.label, RELOCATED_CWD);
        assert_eq!(project.cost, before.cost);
        assert_eq!(project.subscription_cost, before.subscription_cost);
        assert_eq!(project.tokens, before.total_tokens());
        assert_eq!(project.turns, before.turns());
        before.by_project.clear();
        after.by_project.clear();
        assert_eq!(after, before);

        persistent.record_at(&turn(MODEL, Some(0.0)), HOUR).unwrap();
        assert!(
            persistent
                .lifetime()
                .unwrap()
                .by_project
                .iter()
                .any(|project| project.usage.label == CWD)
        );
    }

    #[test]
    fn spend_outlives_the_session_that_produced_it() {
        let (_temp, dir) = state_dir();
        let mut session: Session<Value, Value, Value> = Session::new(MODEL, CWD);
        session.save(&dir).unwrap();
        ledger(&dir).record_at(&turn(MODEL, Some(7.0)), 0).unwrap();

        Session::<Value, Value, Value>::delete(session.id, &dir).unwrap();

        let rows = ledger(&dir).buckets(None).unwrap();
        assert_eq!(rows.len(), 1, "{SURVIVES_DELETE}");
        assert_eq!(rows[0].cost, 7.0, "{SURVIVES_DELETE}");
    }

    /// A [`linked_pair`] with a state directory beside it, returning the main
    /// checkout and the worktree, each with a [`NESTED`] directory.
    fn checkouts() -> (TempDir, StateDir, PathBuf, PathBuf) {
        let (temp, base) = canonical_tempdir();
        let (main, worktree) = linked_pair(&base);
        for root in [&main, &worktree] {
            fs::create_dir_all(root.join(NESTED)).unwrap();
        }
        (
            temp,
            StateDir::from_path(base.join(STATE_DIR)),
            main,
            worktree,
        )
    }

    fn turn_in(cwd: &Path, cost: f64) -> TurnUsage {
        TurnUsage {
            cwd: text(cwd),
            ..turn(MODEL, Some(cost))
        }
    }

    fn text(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn a_lifetime_folds_checkouts_into_their_project() {
        let (_temp, dir, main, worktree) = checkouts();
        let ledger = ledger(&dir);
        for (cwd, cost) in [
            (main.clone(), 1.0),
            (main.join(NESTED), 1.0),
            (worktree.join(NESTED), 4.0),
        ] {
            ledger.record_at(&turn_in(&cwd, cost), 0).unwrap();
        }

        let lifetime = ledger.lifetime().unwrap();

        assert_eq!(lifetime.by_project.len(), 1, "{PLACES_FOLD}");
        let project = &lifetime.by_project[0];
        assert_eq!(project.usage.label, text(&main));
        assert_eq!(project.usage.cost, 6.0);
        let worktrees: Vec<(&str, Option<&str>, f64)> = project
            .worktrees
            .iter()
            .map(|row| (row.label.as_str(), row.project.as_deref(), row.cost))
            .collect();
        let (main, worktree) = (text(&main), text(&worktree));
        assert_eq!(
            worktrees,
            [
                (worktree.as_str(), Some(main.as_str()), 4.0),
                (main.as_str(), Some(main.as_str()), 2.0)
            ],
            "{PLACES_FOLD}"
        );
        assert_eq!(ledger.project_lifetime(&main).unwrap(), lifetime);
        assert!(ledger.project_lifetime(CWD).unwrap().is_empty());
    }

    #[test]
    fn a_session_in_a_removed_worktree_keeps_the_place_of_its_spend() -> Result<(), Box<dyn Error>>
    {
        let (_temp, dir, main, worktree) = checkouts();
        ledger(&dir).record_at(&turn_in(&worktree, 1.0), 0)?;
        let mut session: Session<Value, Value, Value> = Session::new(MODEL, &text(&worktree));
        let usage = StoredTokenUsage {
            input: 10,
            cost: Some(1.0),
            ..Default::default()
        };
        session.add_model_usage(MODEL, LedgerPurpose::Chat, usage);
        session.save(&dir)?;
        fs::remove_dir_all(&worktree)?;
        let db = SessionDatabase::open_state(&dir)?;

        let (main, worktree) = (text(&main), text(&worktree));
        let rows = db.session_usage_ranking(None, i64::MAX, Some(&main), Some(&worktree), 1)?;

        assert_eq!(rows.len(), 1, "{REMOVED_WORKTREE_PLACE}");
        let placed = &rows[0].session;
        assert_eq!(
            (placed.project.as_str(), placed.worktree.as_str()),
            (main.as_str(), worktree.as_str()),
            "{REMOVED_WORKTREE_PLACE}"
        );
        Ok(())
    }

    #[test]
    fn a_worktree_path_two_projects_used_counts_under_each() {
        let (_temp, dir, main, worktree) = checkouts();
        let ledger = ledger(&dir);
        ledger.record_at(&turn_in(&worktree, 4.0), 0).unwrap();
        ledger.record_at(&turn_in(&worktree, 3.0), HOUR).unwrap();
        SessionDatabase::open_state(&dir)
            .unwrap()
            .connection()
            .execute(
                "UPDATE usage_ledger SET project = ?1 WHERE bucket_start = ?2",
                params![REUSED_PATH_PROJECT, bucket_for(HOUR)],
            )
            .unwrap();

        let lifetime = ledger.lifetime().unwrap();

        let split: Vec<(&str, Vec<(&str, f64)>)> = lifetime
            .by_project
            .iter()
            .map(|project| {
                let worktrees = project.worktrees.iter();
                let worktrees = worktrees.map(|row| (row.label.as_str(), row.cost));
                (project.usage.label.as_str(), worktrees.collect())
            })
            .collect();
        let (main, worktree) = (text(&main), text(&worktree));
        assert_eq!(
            split,
            [
                (main.as_str(), vec![(worktree.as_str(), 4.0)]),
                (REUSED_PATH_PROJECT, vec![(worktree.as_str(), 3.0)]),
            ],
            "{REUSED_PATH_SPLITS}"
        );
    }

    #[test_case(Split::Project ; "project")]
    #[test_case(Split::Worktree ; "worktree")]
    fn report_groups_places_before_capping_them(split: Split) -> Result<(), UsageReportError> {
        let (_temp, dir, main, worktree) = checkouts();
        let ledger = ledger(&dir);
        for n in 0..=MAX_KEYS {
            let cwd = worktree.join(NESTED).join(n.to_string());
            fs::create_dir_all(&cwd).unwrap();
            ledger.record_at(&turn_in(&cwd, REPORT_COST), 0)?;
        }
        let (report, _) = UsageReport::read(
            Some(&ledger.database),
            &UsageQuery {
                from: None,
                to: HOUR as i64,
                filters: UsageFilters::default(),
            },
            &TimeZone::UTC,
            Step::Hour,
            split.clone(),
            None,
            false,
        )?;
        let (breakdown, label) = match split {
            Split::Project => (report.breakdowns.project, main),
            _ => (report.breakdowns.worktree, worktree),
        };
        assert_eq!(breakdown.rows.len(), 1, "{PLACES_FOLD}");
        assert_eq!(breakdown.rows[0].label, text(&label));
        assert!(breakdown.other.is_none(), "{PLACES_FOLD}");
        let point = &report.series.points[0];
        assert_eq!(point.parts.keys().collect::<Vec<_>>(), [&text(&label)]);
        assert!(point.other.is_none(), "{PLACES_FOLD}");
        Ok(())
    }

    #[test]
    fn a_chosen_worktree_still_lists_its_siblings() -> Result<(), UsageReportError> {
        let (_temp, dir, main, worktree) = checkouts();
        let ledger = ledger(&dir);
        for cwd in [&main, &worktree] {
            ledger.record_at(&turn_in(cwd, REPORT_COST), 0)?;
        }
        ledger.record_at(&turn_in(Path::new(CWD), REPORT_COST), 0)?;
        let (main, worktree) = (text(&main), text(&worktree));

        let (report, _) = UsageReport::read(
            Some(&ledger.database),
            &UsageQuery {
                from: None,
                to: HOUR as i64,
                filters: UsageFilters {
                    project: Some(main.clone()),
                    worktree: Some(worktree.clone()),
                    ..UsageFilters::default()
                },
            },
            &TimeZone::UTC,
            Step::Hour,
            Split::Worktree,
            None,
            false,
        )?;

        let places: Vec<(&str, &str)> = report
            .places
            .iter()
            .map(|place| (place.project.as_str(), place.worktree.as_str()))
            .collect();
        let mut expected = [
            (CWD, CWD),
            (main.as_str(), main.as_str()),
            (main.as_str(), worktree.as_str()),
        ];
        expected.sort();
        assert_eq!(places, expected, "{SIBLINGS_LISTED}");
        Ok(())
    }

    #[test_case(true, false, 2 ; "project")]
    #[test_case(false, true, 1 ; "worktree")]
    #[test_case(false, false, 3 ; "everywhere")]
    fn session_ranking_filters_by_place(
        by_project: bool,
        by_worktree: bool,
        expected: usize,
    ) -> Result<(), Box<dyn Error>> {
        let (_temp, dir, main, worktree) = checkouts();
        let usage = StoredTokenUsage {
            input: 10,
            cost: Some(REPORT_COST),
            ..Default::default()
        };
        for cwd in [main.join(NESTED), worktree.join(NESTED), PathBuf::from(CWD)] {
            let mut session: Session<Value, Value, Value> = Session::new(MODEL, &text(&cwd));
            session.add_model_usage(MODEL, LedgerPurpose::Chat, usage);
            session.save(&dir)?;
        }
        let project = by_project.then(|| text(&main));
        let place = by_worktree.then(|| text(&worktree));

        let rows = SessionDatabase::open_read_only(&dir)?.session_usage_ranking(
            None,
            i64::MAX,
            project.as_deref(),
            place.as_deref(),
            u32::MAX,
        )?;

        assert_eq!(rows.len(), expected);
        let main = text(&main);
        assert!(
            rows.iter()
                .all(|row| row.session.project == main || row.session.project == CWD)
        );
        Ok(())
    }
}
