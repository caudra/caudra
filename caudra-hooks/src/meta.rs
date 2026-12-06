use std::time::Duration;

use jiff::tz::TimeZone;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use workcell_js_runtime::{HeaderError, ScalarKind, parse_header};

use caudra_apps::schedule::Cron;

use crate::args::{ArgDecl, parse_decls};
use crate::event::{
    Admission, Audience, CommissionOutcome, EventDetail, GoalVerdict, InputKind, WorkState,
};

pub const META_VARIABLE: &str = "meta";
pub const MAX_SOURCE_BYTES: usize = 64 * 1024;
pub const MAX_NAME_BYTES: usize = 64;
pub const MAX_DESCRIPTION_BYTES: usize = 512;
pub const MAX_TRIGGERS: usize = 8;
/// The longest `after` delay or `cooldown`.
pub const MAX_WAIT: Duration = Duration::from_hours(24);
pub const DEFAULT_MAX_PER_HOUR: u32 = 12;
pub const MAX_PER_HOUR: u32 = 600;
/// The longest a hook stays armed when its header sets `expires`.
pub const MAX_EXPIRES: Duration = Duration::from_hours(30 * 24);
const MIN_PER_HOUR: u32 = 1;
/// The most entries a header list holds.
pub const MAX_ENTRIES: usize = 16;
const MAX_HANDLE_BYTES: usize = 32;
const MAX_LABEL_BYTES: usize = 256;
/// Ends a sender pattern; alone, it matches every sender.
pub const NAME_WILDCARD: &str = "*";
const NAME_PREFIX: char = '@';
const PREFIX_WILDCARD: &str = "-*";
const HEADER_SCALARS: [ScalarKind; 4] = [
    ScalarKind::String,
    ScalarKind::Integer,
    ScalarKind::Float,
    ScalarKind::Bool,
];
const DEFAULT_INPUTS: [InputKind; 6] = [
    InputKind::Permission,
    InputKind::Question,
    InputKind::Plan,
    InputKind::Auth,
    InputKind::Plugin,
    InputKind::Autopilot,
];
const DEFAULT_VERDICTS: [GoalVerdict; 3] = [
    GoalVerdict::Met,
    GoalVerdict::Impossible,
    GoalVerdict::Cleared,
];
const DEFAULT_AUDIENCES: [Audience; 3] = [Audience::Direct, Audience::Topic, Audience::Broadcast];
const DEFAULT_ADMISSIONS: [Admission; 1] = [Admission::Queued];
const DEFAULT_STATES: [WorkState; 3] = [
    WorkState::Completed,
    WorkState::Failed,
    WorkState::Cancelled,
];
const DEFAULT_OUTCOMES: [CommissionOutcome; 5] = [
    CommissionOutcome::Completed,
    CommissionOutcome::Failed,
    CommissionOutcome::DeadlineExceeded,
    CommissionOutcome::Declined,
    CommissionOutcome::Cancelled,
];
const DEFAULT_CATCH_UP: CatchUp = CatchUp::Once;
const FIELD_NAME: &str = "name";
const FIELD_DESCRIPTION: &str = "description";
const FIELD_TRIGGERS: &str = "triggers";
const FIELD_ARGS: &str = "args";
const FIELD_LIMITS: &str = "limits";
const FIELD_COOLDOWN: &str = "cooldown";
const FIELD_MAX_PER_HOUR: &str = "max_per_hour";
const FIELD_MAX_TURNS_PER_HOUR: &str = "max_turns_per_hour";
const FIELD_EXPIRES: &str = "expires";
const FIELD_TIMEZONE: &str = "timezone";
const FIELD_AFTER: &str = "after";
const FIELD_INPUTS: &str = "inputs";
const FIELD_VERDICTS: &str = "verdicts";
const FIELD_AUDIENCES: &str = "audiences";
const FIELD_TOPICS: &str = "topics";
const FIELD_SENDERS: &str = "senders";
const FIELD_SCRIPTS: &str = "scripts";
const FIELD_ADMISSIONS: &str = "admissions";
const FIELD_CONSUME: &str = "consume";
const FIELD_GROUPS: &str = "groups";
const FIELD_STATES: &str = "states";
const FIELD_ASSIGNEES: &str = "assignees";
const FIELD_CRON: &str = "cron";
pub const INVALID_NAME: &str = "must be kebab-case: lowercase ASCII letters or digits separated by single hyphens, at most 64 bytes";
pub const BLANK_DESCRIPTION: &str = "must not be blank";
pub const DESCRIPTION_TOO_LONG: &str = "must be at most 512 bytes";
pub const TRIGGER_COUNT: &str = "must hold 1 to 8 triggers";
pub const EXPECTED_DURATION: &str = "expected a duration such as \"2m\"";
pub const WAIT_TOO_LONG: &str = "must be at most 24h";
pub const CONSUME_NEEDS_QUEUED: &str = "needs admissions: [\"queued\"]";
pub const EMPTY_LIST: &str = "must not be empty";
pub const TOO_MANY_ENTRIES: &str = "must hold at most 16 entries";
pub const DUPLICATE_ENTRY: &str = "repeats an earlier entry";
pub const INVALID_SENDER: &str = "expected \"@name\", \"@prefix-*\" or \"*\"";
pub const INVALID_LABEL: &str =
    "expected a script label of 1 to 256 bytes without control or invisible characters";
pub const INVALID_GROUP: &str = "expected a consumer group name: 1 to 32 lowercase letters, digits and hyphens, starting with a letter or digit";
pub const PER_HOUR_RANGE: &str = "must be from 1 to 600";
pub const EXPIRES_RANGE: &str = "must be more than 0s and at most 30 days";
pub const UNKNOWN_TIMEZONE: &str = "expected an IANA time zone such as \"Europe/Berlin\"";

/// The validated `export const meta = {…}` header of a hook handler, read without running it,
/// or the same fields a prompt hook registers beside its prompt.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HookMeta {
    pub name: String,
    pub description: String,
    pub triggers: Vec<Trigger>,
    pub args: Vec<ArgDecl>,
    pub limits: HookLimits,
    /// How long the hook stays armed; armed until disarmed when unset.
    pub expires: Option<Duration>,
    /// IANA zone for `now()` and schedules; the system zone when unset.
    pub timezone: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Trigger {
    Armed,
    Idle {
        delay: Duration,
    },
    NeedsInput {
        delay: Duration,
        inputs: Vec<InputKind>,
    },
    GoalFinished {
        verdicts: Vec<GoalVerdict>,
    },
    MessageReceived(MessageFilter),
    WorkFinished {
        /// Every group the session published to when empty.
        groups: Vec<String>,
        states: Vec<WorkState>,
    },
    CommissionFinished {
        /// `@name`, `@prefix-*` or `*`; every assignee when empty.
        assignees: Vec<String>,
        states: Vec<CommissionOutcome>,
    },
    Schedule(Schedule),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MessageFilter {
    pub audiences: Vec<Audience>,
    /// Topic patterns in the messaging topic grammar; any topic when empty.
    pub topics: Vec<String>,
    /// `@name`, `@prefix-*` or `*`. With `scripts`, the sender must match one of either.
    pub senders: Vec<String>,
    /// Script labels.
    pub scripts: Vec<String>,
    pub admissions: Vec<Admission>,
    /// Mail another hook sent counts too.
    pub from_hooks: bool,
    /// Matching messages go to the hook instead of the model.
    pub consume: bool,
}

/// A five-field cron expression, read in the hook's time zone by `caudra_apps::schedule`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Schedule {
    pub expression: String,
    #[serde(skip)]
    pub cron: Cron,
    pub catch_up: CatchUp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CatchUp {
    Once,
    Skip,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookLimits {
    pub cooldown: Duration,
    pub max_per_hour: u32,
    /// Turns this hook may start per rolling hour, within the session's `[hooks]` budget.
    pub max_turns_per_hour: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerKind {
    Armed,
    Idle,
    NeedsInput,
    GoalFinished,
    MessageReceived,
    WorkFinished,
    CommissionFinished,
    Schedule,
}

impl TriggerKind {
    /// A limit defers a one-shot event and retries it; it records a recurring one as
    /// `rate_limited`.
    pub const fn is_one_shot(self) -> bool {
        !matches!(self, Self::Idle | Self::NeedsInput | Self::Schedule)
    }

    /// A waiting event of these kinds is replaced by a newer one, and dropped at restart,
    /// because resume fires `armed` and schedules apply `catch_up`.
    pub const fn coalesces(self) -> bool {
        matches!(
            self,
            Self::Armed | Self::Idle | Self::NeedsInput | Self::Schedule
        )
    }
}

impl Trigger {
    pub const fn kind(&self) -> TriggerKind {
        match self {
            Self::Armed => TriggerKind::Armed,
            Self::Idle { .. } => TriggerKind::Idle,
            Self::NeedsInput { .. } => TriggerKind::NeedsInput,
            Self::GoalFinished { .. } => TriggerKind::GoalFinished,
            Self::MessageReceived(_) => TriggerKind::MessageReceived,
            Self::WorkFinished { .. } => TriggerKind::WorkFinished,
            Self::CommissionFinished { .. } => TriggerKind::CommissionFinished,
            Self::Schedule(_) => TriggerKind::Schedule,
        }
    }
}

impl EventDetail {
    pub const fn kind(&self) -> TriggerKind {
        match self {
            Self::Armed { .. } => TriggerKind::Armed,
            Self::Idle(_) => TriggerKind::Idle,
            Self::NeedsInput { .. } => TriggerKind::NeedsInput,
            Self::GoalFinished(_) => TriggerKind::GoalFinished,
            Self::MessageReceived(_) => TriggerKind::MessageReceived,
            Self::WorkFinished(_) => TriggerKind::WorkFinished,
            Self::CommissionFinished(_) => TriggerKind::CommissionFinished,
            Self::Schedule { .. } => TriggerKind::Schedule,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MetaError {
    #[error("the source is {bytes} bytes; the limit is {MAX_SOURCE_BYTES}")]
    SourceTooLarge { bytes: usize },
    #[error("the first statement must be `export const {META_VARIABLE} = {{ … }};`")]
    NotFirst,
    #[error(transparent)]
    Header(HeaderError),
    /// `path` addresses the offending value, such as `meta.triggers[1].after`.
    #[error("{path}: {reason}")]
    Invalid { path: String, reason: String },
}

impl From<HeaderError> for MetaError {
    fn from(error: HeaderError) -> Self {
        match error {
            HeaderError::NotFirst => Self::NotFirst,
            other => Self::Header(other),
        }
    }
}

impl Default for HookLimits {
    fn default() -> Self {
        Self {
            cooldown: Duration::ZERO,
            max_per_hour: DEFAULT_MAX_PER_HOUR,
            max_turns_per_hour: None,
        }
    }
}

/// Sections whose errors deserve their own path stay JSON until they are parsed on their own.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMeta {
    name: String,
    description: String,
    triggers: Vec<Value>,
    #[serde(default)]
    args: Map<String, Value>,
    limits: Option<Value>,
    expires: Option<String>,
    timezone: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum RawTrigger {
    Armed {},
    Idle {
        after: Option<String>,
    },
    NeedsInput {
        after: Option<String>,
        inputs: Option<Vec<InputKind>>,
    },
    GoalFinished {
        verdicts: Option<Vec<GoalVerdict>>,
    },
    MessageReceived(RawMessageFilter),
    WorkFinished {
        #[serde(default)]
        groups: Vec<String>,
        states: Option<Vec<WorkState>>,
    },
    CommissionFinished {
        #[serde(default)]
        assignees: Vec<String>,
        states: Option<Vec<CommissionOutcome>>,
    },
    Schedule(RawSchedule),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMessageFilter {
    audiences: Option<Vec<Audience>>,
    #[serde(default)]
    topics: Vec<String>,
    #[serde(default)]
    senders: Vec<String>,
    #[serde(default)]
    scripts: Vec<String>,
    admissions: Option<Vec<Admission>>,
    #[serde(default)]
    from_hooks: bool,
    #[serde(default)]
    consume: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSchedule {
    cron: String,
    catch_up: Option<CatchUp>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLimits {
    cooldown: Option<String>,
    max_per_hour: Option<i64>,
    max_turns_per_hour: Option<i64>,
}

/// Reads and validates the header without running the script. An invalid value is reported
/// with its path, such as `meta.triggers[1].after`.
pub fn parse_meta(source: &str) -> Result<HookMeta, MetaError> {
    parse_script(source).map(|(meta, _)| meta)
}

/// The header and the body that runs after it, with every line and column where it was.
pub fn parse_script(source: &str) -> Result<(HookMeta, String), MetaError> {
    within_size(source)?;
    let header = parse_header(source, META_VARIABLE, &HEADER_SCALARS)?;
    let body = header.body(source);
    Ok((meta_from(header.value)?, body))
}

/// Validates a header given as data, as a prompt hook registers it.
pub fn meta_from(header: Value) -> Result<HookMeta, MetaError> {
    let raw: RawMeta = section(META_VARIABLE, header)?;
    let path = |key: &str| field(META_VARIABLE, key);
    if !is_valid_name(&raw.name) {
        return Err(invalid(&path(FIELD_NAME), INVALID_NAME));
    }
    if raw.description.trim().is_empty() {
        return Err(invalid(&path(FIELD_DESCRIPTION), BLANK_DESCRIPTION));
    }
    if raw.description.len() > MAX_DESCRIPTION_BYTES {
        return Err(invalid(&path(FIELD_DESCRIPTION), DESCRIPTION_TOO_LONG));
    }
    let triggers_path = path(FIELD_TRIGGERS);
    if raw.triggers.is_empty() || raw.triggers.len() > MAX_TRIGGERS {
        return Err(invalid(&triggers_path, TRIGGER_COUNT));
    }
    let triggers = raw
        .triggers
        .into_iter()
        .enumerate()
        .map(|(index, trigger)| parse_trigger(&item(&triggers_path, index), trigger))
        .collect::<Result<Vec<_>, _>>()?;
    let args_path = path(FIELD_ARGS);
    let args = parse_decls(&args_path, raw.args)?;
    let limits = raw
        .limits
        .map(|limits| parse_limits(&path(FIELD_LIMITS), limits))
        .transpose()?
        .unwrap_or_default();
    let expires = raw
        .expires
        .map(|expires| lifetime(&path(FIELD_EXPIRES), &expires))
        .transpose()?;
    if raw
        .timezone
        .as_deref()
        .is_some_and(|zone| TimeZone::get(zone).is_err())
    {
        return Err(invalid(&path(FIELD_TIMEZONE), UNKNOWN_TIMEZONE));
    }
    Ok(HookMeta {
        name: raw.name,
        description: raw.description,
        triggers,
        args,
        limits,
        expires,
        timezone: raw.timezone,
    })
}

fn parse_trigger(path: &str, value: Value) -> Result<Trigger, MetaError> {
    let option = |key: &str| field(path, key);
    Ok(match section::<RawTrigger>(path, value)? {
        RawTrigger::Armed {} => Trigger::Armed,
        RawTrigger::Idle { after } => Trigger::Idle {
            delay: wait(&option(FIELD_AFTER), after)?,
        },
        RawTrigger::NeedsInput { after, inputs } => Trigger::NeedsInput {
            delay: wait(&option(FIELD_AFTER), after)?,
            inputs: options(&option(FIELD_INPUTS), inputs, &DEFAULT_INPUTS)?,
        },
        RawTrigger::GoalFinished { verdicts } => Trigger::GoalFinished {
            verdicts: options(&option(FIELD_VERDICTS), verdicts, &DEFAULT_VERDICTS)?,
        },
        RawTrigger::MessageReceived(filter) => {
            Trigger::MessageReceived(parse_filter(path, filter)?)
        }
        RawTrigger::WorkFinished { groups, states } => Trigger::WorkFinished {
            groups: entries(
                &option(FIELD_GROUPS),
                groups,
                checked(is_handle, INVALID_GROUP),
            )?,
            states: options(&option(FIELD_STATES), states, &DEFAULT_STATES)?,
        },
        RawTrigger::CommissionFinished { assignees, states } => Trigger::CommissionFinished {
            assignees: entries(
                &option(FIELD_ASSIGNEES),
                assignees,
                checked(is_sender_pattern, INVALID_SENDER),
            )?,
            states: options(&option(FIELD_STATES), states, &DEFAULT_OUTCOMES)?,
        },
        RawTrigger::Schedule(schedule) => Trigger::Schedule(parse_schedule(path, schedule)?),
    })
}

fn parse_filter(path: &str, raw: RawMessageFilter) -> Result<MessageFilter, MetaError> {
    let option = |key: &str| field(path, key);
    let admissions = options(
        &option(FIELD_ADMISSIONS),
        raw.admissions,
        &DEFAULT_ADMISSIONS,
    )?;
    if raw.consume && admissions != [Admission::Queued] {
        return Err(invalid(&option(FIELD_CONSUME), CONSUME_NEEDS_QUEUED));
    }
    Ok(MessageFilter {
        audiences: options(&option(FIELD_AUDIENCES), raw.audiences, &DEFAULT_AUDIENCES)?,
        topics: entries(&option(FIELD_TOPICS), raw.topics, opaque)?,
        senders: entries(
            &option(FIELD_SENDERS),
            raw.senders,
            checked(is_sender_pattern, INVALID_SENDER),
        )?,
        scripts: entries(
            &option(FIELD_SCRIPTS),
            raw.scripts,
            checked(is_label, INVALID_LABEL),
        )?,
        admissions,
        from_hooks: raw.from_hooks,
        consume: raw.consume,
    })
}

fn parse_schedule(path: &str, raw: RawSchedule) -> Result<Schedule, MetaError> {
    let cron = raw
        .cron
        .parse::<Cron>()
        .map_err(|error| invalid(&field(path, FIELD_CRON), error.to_string()))?;
    Ok(Schedule {
        expression: raw.cron,
        cron,
        catch_up: raw.catch_up.unwrap_or(DEFAULT_CATCH_UP),
    })
}

fn parse_limits(path: &str, value: Value) -> Result<HookLimits, MetaError> {
    let raw: RawLimits = section(path, value)?;
    let per_hour = |key: &str, given: i64| {
        u32::try_from(given)
            .ok()
            .filter(|rate| (MIN_PER_HOUR..=MAX_PER_HOUR).contains(rate))
            .ok_or_else(|| invalid(&field(path, key), PER_HOUR_RANGE))
    };
    Ok(HookLimits {
        cooldown: wait(&field(path, FIELD_COOLDOWN), raw.cooldown)?,
        max_per_hour: raw.max_per_hour.map_or(Ok(DEFAULT_MAX_PER_HOUR), |given| {
            per_hour(FIELD_MAX_PER_HOUR, given)
        })?,
        max_turns_per_hour: raw
            .max_turns_per_hour
            .map(|given| per_hour(FIELD_MAX_TURNS_PER_HOUR, given))
            .transpose()?,
    })
}

fn lifetime(path: &str, value: &str) -> Result<Duration, MetaError> {
    match duration(path, value)? {
        expires if expires.is_zero() || expires > MAX_EXPIRES => Err(invalid(path, EXPIRES_RANGE)),
        expires => Ok(expires),
    }
}

pub(crate) fn within_size(source: &str) -> Result<(), MetaError> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err(MetaError::SourceTooLarge {
            bytes: source.len(),
        });
    }
    Ok(())
}

/// Deserializes one section of the header, reporting shape errors under its path.
pub(crate) fn section<T: DeserializeOwned>(path: &str, value: Value) -> Result<T, MetaError> {
    serde_json::from_value(value).map_err(|error| invalid(path, error.to_string()))
}

pub(crate) fn invalid(path: &str, reason: impl Into<String>) -> MetaError {
    MetaError::Invalid {
        path: path.to_owned(),
        reason: reason.into(),
    }
}

pub(crate) fn field(path: &str, key: &str) -> String {
    format!("{path}.{key}")
}

fn item(path: &str, index: usize) -> String {
    format!("{path}[{index}]")
}

/// Parses each entry of a list of at most [`MAX_ENTRIES`] and refuses a repeated result.
pub(crate) fn entries<I, T: PartialEq>(
    path: &str,
    given: Vec<I>,
    parse: impl Fn(&str, I) -> Result<T, MetaError>,
) -> Result<Vec<T>, MetaError> {
    if given.len() > MAX_ENTRIES {
        return Err(invalid(path, TOO_MANY_ENTRIES));
    }
    let mut parsed = Vec::with_capacity(given.len());
    for (index, entry) in given.into_iter().enumerate() {
        let entry_path = item(path, index);
        let value = parse(&entry_path, entry)?;
        if parsed.contains(&value) {
            return Err(invalid(&entry_path, DUPLICATE_ENTRY));
        }
        parsed.push(value);
    }
    Ok(parsed)
}

/// `default` when the option is absent; a given list must name at least one.
fn options<T: Clone + PartialEq>(
    path: &str,
    given: Option<Vec<T>>,
    default: &[T],
) -> Result<Vec<T>, MetaError> {
    match given {
        None => Ok(default.to_vec()),
        Some(given) if given.is_empty() => Err(invalid(path, EMPTY_LIST)),
        Some(given) => entries(path, given, |_, option| Ok(option)),
    }
}

fn checked(
    valid: fn(&str) -> bool,
    reason: &'static str,
) -> impl Fn(&str, String) -> Result<String, MetaError> {
    move |path, entry| {
        if valid(&entry) {
            Ok(entry)
        } else {
            Err(invalid(path, reason))
        }
    }
}

/// Topics stay opaque here: the runtime checks them against the messaging grammar.
fn opaque(_path: &str, topic: String) -> Result<String, MetaError> {
    Ok(topic)
}

fn duration(path: &str, value: &str) -> Result<Duration, MetaError> {
    humantime::parse_duration(value).map_err(|_| invalid(path, EXPECTED_DURATION))
}

/// An optional delay of at most [`MAX_WAIT`], zero when absent.
fn wait(path: &str, value: Option<String>) -> Result<Duration, MetaError> {
    let Some(value) = value else {
        return Ok(Duration::ZERO);
    };
    let wait = duration(path, &value)?;
    if wait > MAX_WAIT {
        return Err(invalid(path, WAIT_TOO_LONG));
    }
    Ok(wait)
}

/// Whether `name` can name a hook: kebab-case (`^[a-z0-9]+(-[a-z0-9]+)*$`) within
/// [`MAX_NAME_BYTES`].
pub fn is_valid_name(name: &str) -> bool {
    name.len() <= MAX_NAME_BYTES
        && name.split('-').all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

/// A messaging name or consumer group name, without the `@`.
fn is_handle(name: &str) -> bool {
    name.len() <= MAX_HANDLE_BYTES
        && name
            .bytes()
            .next()
            .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// `@name`, `@prefix-*`, or `*` for every sender.
fn is_sender_pattern(pattern: &str) -> bool {
    pattern == NAME_WILDCARD
        || pattern
            .strip_prefix(NAME_PREFIX)
            .is_some_and(|name| is_handle(name.strip_suffix(PREFIX_WILDCARD).unwrap_or(name)))
}

/// A script sender's label, as `caudra message --from` accepts it.
fn is_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= MAX_LABEL_BYTES
        && !label
            .chars()
            .any(|character| character.is_control() || deceptive(character))
}

/// Invisible and bidirectional characters, which messaging refuses in labels.
fn deceptive(character: char) -> bool {
    matches!(
        character,
        '\u{00ad}'
            | '\u{061c}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{feff}'
    )
}

#[cfg(test)]
mod tests {
    use serde_json::{Number, json};
    use test_case::test_case;

    use super::*;
    use crate::args::{ArgSpec, ArgType};

    const VALID_HEADER: &str = "the header is valid";
    const INVALID_HEADER: &str = "the header is invalid";
    const PROBE: &str = "probe";
    const PROBE_DESCRIPTION: &str = "Probe the header";
    const ARMED: &str = r#"{ kind: "armed" }"#;
    /// The default `max_per_hour` the plan documents.
    const PLAN_MAX_PER_HOUR: u32 = 12;
    const KEEP_GOING: &str = r##"export const meta = {
    name: "keep-going",
    description: "Work through a backlog file during work hours",
    triggers: [{ kind: "idle", after: "2m" }],
    limits: { max_per_hour: 6 },
    args: {
        file: { type: "string", default_value: "TODO.md", description: "Backlog with checkboxes" },
        from_hour: { type: "int", default_value: 9, min: 0, max: 23 },
        until_hour: { type: "int", default_value: 18, min: 1, max: 24 },
    },
};
let t = now();
if (t.weekday in ["sat", "sun"]) || t.hour < args.from_hour || t.hour >= args.until_hour { skip("outside work hours"); }
if event.outcome != "completed" { skip("the last turn ended " + event.outcome); }
if event.last_response.contains("BACKLOG EMPTY") { skip("the backlog is empty"); }
message("Continue with the next unchecked item in " + args.file + ". When none remain, reply with BACKLOG EMPTY.");
"##;
    const GOAL_CHAIN: &str = r##"export const meta = {
    name: "goal-chain",
    description: "Pursue a list of goals in order, starting with the first when armed",
    triggers: [{ kind: "armed" }, { kind: "goal_finished" }],
    args: {
        goals: { type: "list", min: 1, description: "Goal conditions, in order" },
        continuation_limit: { type: "int", default_value: 24, min: 1, max: 100 },
    },
};
let done = state.done ?? [];
if event.trigger == "goal_finished" && event.condition == state.current {
    state.current = ();
    if event.verdict != "met" {
        notify("goal-chain stopped: verdict " + event.verdict);
        return;
    }
    done.push(event.condition);
    state.done = done;
} else if event.session.goal != () {
    skip("another goal is active");
}
let next = args.goals.find(|goal| !(goal in done));
if next == () {
    notify("goal-chain: all " + args.goals.len() + " goals are met");
    return;
}
state.current = set_goal(next, { continuation_limit: args.continuation_limit }).condition;
"##;
    const TASK_TRACKER: &str = r##"export const meta = {
    name: "task-tracker",
    description: "React to the outcomes of tasks this coordinator published",
    triggers: [{ kind: "work_finished", groups: ["swarm-tasks"], states: ["completed", "failed", "paused"] }],
    limits: { max_per_hour: 30 },
};
if event.state == "completed" {
    message("A swarm task finished. Check its result, then publish follow-up tasks to swarm.tasks if any remain.", { attach: event });
} else {
    notify("Swarm task " + event.work + " is " + event.state + " after " + event.attempts + " attempts");
}
"##;
    const BARE_TRIGGERS: &str = r##"export const meta = {
    name: "probe",
    description: "Probe the header",
    triggers: [
        { kind: "armed" },
        { kind: "idle" },
        { kind: "needs_input" },
        { kind: "goal_finished" },
        { kind: "message_received" },
        { kind: "work_finished" },
        { kind: "schedule", cron: "30 2 * * *" },
    ],
};"##;
    const EVERY_OPTION: &str = r##"export const meta = {
    name: "probe",
    description: "Probe the header",
    triggers: [
        { kind: "idle", after: "90s" },
        { kind: "needs_input", after: "5m", inputs: ["messages", "plan", "autopilot"] },
        { kind: "goal_finished", verdicts: ["impossible"] },
        { kind: "message_received", audiences: ["topic"], topics: ["swarm.*"], senders: ["@worker-*", "*"], admissions: ["held"], from_hooks: true },
        { kind: "work_finished", states: ["paused"] },
        { kind: "schedule", cron: "0 * * * *", catch_up: "skip" },
    ],
    limits: { cooldown: "30m", max_per_hour: 600, max_turns_per_hour: 2 },
    expires: "3d",
};"##;

    /// The body calls a function nothing defines, so a header that parses was never run.
    fn script(fields: &str) -> String {
        format!("export const meta = {{ {fields} }};\nundefined_host_call();")
    }

    fn with(fields: &str) -> String {
        script(&format!(
            r#"name: "{PROBE}", description: "{PROBE_DESCRIPTION}", triggers: [{ARMED}], {fields}"#
        ))
    }

    /// `trigger` is `meta.triggers[1]`.
    fn triggered(trigger: &str) -> String {
        script(&format!(
            r#"name: "{PROBE}", description: "{PROBE_DESCRIPTION}", triggers: [{ARMED}, {trigger}]"#
        ))
    }

    fn named(name: &str, description: &str) -> String {
        script(&format!(
            r#"name: "{name}", description: "{description}", triggers: [{ARMED}]"#
        ))
    }

    fn repeated(entry: &str, count: usize) -> String {
        vec![entry; count].join(", ")
    }

    fn rejection(source: &str) -> String {
        parse_meta(source).expect_err(INVALID_HEADER).to_string()
    }

    fn at_path(path: &str, reason: &str) -> String {
        format!("{path}: {reason}")
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn schedule(expression: &str, catch_up: CatchUp) -> Schedule {
        Schedule {
            expression: expression.to_owned(),
            cron: expression.parse().expect(VALID_HEADER),
            catch_up,
        }
    }

    fn rate(max_per_hour: u32) -> HookLimits {
        HookLimits {
            cooldown: Duration::ZERO,
            max_per_hour,
            max_turns_per_hour: None,
        }
    }

    fn header(name: &str, description: &str) -> HookMeta {
        HookMeta {
            name: name.to_owned(),
            description: description.to_owned(),
            triggers: Vec::new(),
            args: Vec::new(),
            limits: rate(PLAN_MAX_PER_HOUR),
            expires: None,
            timezone: None,
        }
    }

    fn arg(name: &str, spec: ArgSpec) -> ArgDecl {
        ArgDecl {
            name: name.to_owned(),
            spec,
        }
    }

    fn spec(kind: ArgType) -> ArgSpec {
        ArgSpec {
            kind,
            default: None,
            min: None,
            max: None,
            choices: Vec::new(),
            description: None,
            example: None,
        }
    }

    fn int(default: i64, min: i64, max: i64) -> ArgSpec {
        ArgSpec {
            default: Some(json!(default)),
            min: Some(Number::from(min)),
            max: Some(Number::from(max)),
            ..spec(ArgType::Int)
        }
    }

    fn default_inputs() -> Vec<InputKind> {
        vec![
            InputKind::Permission,
            InputKind::Question,
            InputKind::Plan,
            InputKind::Auth,
            InputKind::Plugin,
            InputKind::Autopilot,
        ]
    }

    fn default_verdicts() -> Vec<GoalVerdict> {
        vec![
            GoalVerdict::Met,
            GoalVerdict::Impossible,
            GoalVerdict::Cleared,
        ]
    }

    fn default_filter() -> MessageFilter {
        MessageFilter {
            audiences: vec![Audience::Direct, Audience::Topic, Audience::Broadcast],
            topics: Vec::new(),
            senders: Vec::new(),
            scripts: Vec::new(),
            admissions: vec![Admission::Queued],
            from_hooks: false,
            consume: false,
        }
    }

    fn keep_going() -> HookMeta {
        HookMeta {
            triggers: vec![Trigger::Idle {
                delay: Duration::from_mins(2),
            }],
            limits: rate(6),
            args: vec![
                arg(
                    "file",
                    ArgSpec {
                        default: Some(json!("TODO.md")),
                        description: Some("Backlog with checkboxes".to_owned()),
                        ..spec(ArgType::String)
                    },
                ),
                arg("from_hour", int(9, 0, 23)),
                arg("until_hour", int(18, 1, 24)),
            ],
            ..header(
                "keep-going",
                "Work through a backlog file during work hours",
            )
        }
    }

    fn goal_chain() -> HookMeta {
        HookMeta {
            triggers: vec![
                Trigger::Armed,
                Trigger::GoalFinished {
                    verdicts: default_verdicts(),
                },
            ],
            args: vec![
                arg(
                    "goals",
                    ArgSpec {
                        min: Some(Number::from(1)),
                        description: Some("Goal conditions, in order".to_owned()),
                        ..spec(ArgType::List)
                    },
                ),
                arg("continuation_limit", int(24, 1, 100)),
            ],
            ..header(
                "goal-chain",
                "Pursue a list of goals in order, starting with the first when armed",
            )
        }
    }

    fn task_tracker() -> HookMeta {
        HookMeta {
            triggers: vec![Trigger::WorkFinished {
                groups: strings(&["swarm-tasks"]),
                states: vec![WorkState::Completed, WorkState::Failed, WorkState::Paused],
            }],
            limits: rate(30),
            ..header(
                "task-tracker",
                "React to the outcomes of tasks this coordinator published",
            )
        }
    }

    #[test_case(KEEP_GOING, keep_going(); "keep_going_example")]
    #[test_case(GOAL_CHAIN, goal_chain(); "goal_chain_example")]
    #[test_case(TASK_TRACKER, task_tracker(); "task_tracker_example")]
    fn the_plan_examples_parse(source: &str, expected: HookMeta) {
        assert_eq!(parse_meta(source), Ok(expected));
    }

    #[test]
    fn omitted_options_take_their_defaults() {
        assert_eq!(
            parse_meta(BARE_TRIGGERS),
            Ok(HookMeta {
                triggers: vec![
                    Trigger::Armed,
                    Trigger::Idle {
                        delay: Duration::ZERO,
                    },
                    Trigger::NeedsInput {
                        delay: Duration::ZERO,
                        inputs: default_inputs(),
                    },
                    Trigger::GoalFinished {
                        verdicts: default_verdicts(),
                    },
                    Trigger::MessageReceived(default_filter()),
                    Trigger::WorkFinished {
                        groups: Vec::new(),
                        states: vec![
                            WorkState::Completed,
                            WorkState::Failed,
                            WorkState::Cancelled,
                        ],
                    },
                    Trigger::Schedule(schedule("30 2 * * *", CatchUp::Once)),
                ],
                ..header(PROBE, PROBE_DESCRIPTION)
            })
        );
    }

    #[test]
    fn given_options_replace_the_defaults() {
        assert_eq!(
            parse_meta(EVERY_OPTION),
            Ok(HookMeta {
                triggers: vec![
                    Trigger::Idle {
                        delay: Duration::from_secs(90),
                    },
                    Trigger::NeedsInput {
                        delay: Duration::from_mins(5),
                        inputs: vec![InputKind::Messages, InputKind::Plan, InputKind::Autopilot],
                    },
                    Trigger::GoalFinished {
                        verdicts: vec![GoalVerdict::Impossible],
                    },
                    Trigger::MessageReceived(MessageFilter {
                        audiences: vec![Audience::Topic],
                        topics: strings(&["swarm.*"]),
                        senders: strings(&["@worker-*", NAME_WILDCARD]),
                        scripts: Vec::new(),
                        admissions: vec![Admission::Held],
                        from_hooks: true,
                        consume: false,
                    }),
                    Trigger::WorkFinished {
                        groups: Vec::new(),
                        states: vec![WorkState::Paused],
                    },
                    Trigger::Schedule(schedule("0 * * * *", CatchUp::Skip)),
                ],
                limits: HookLimits {
                    cooldown: Duration::from_mins(30),
                    max_per_hour: MAX_PER_HOUR,
                    max_turns_per_hour: Some(2),
                },
                expires: Some(Duration::from_hours(3 * 24)),
                ..header(PROBE, PROBE_DESCRIPTION)
            })
        );
    }

    #[test_case(r#"{ kind: "commission_finished" }"#, Vec::new(), DEFAULT_OUTCOMES.to_vec(); "every_assignee_and_state_by_default")]
    #[test_case(r#"{ kind: "commission_finished", assignees: ["@builder-*"], states: ["deadline_exceeded"] }"#, strings(&["@builder-*"]), vec![CommissionOutcome::DeadlineExceeded]; "given_assignees_and_states")]
    fn commission_finished_reads_its_options(
        trigger: &str,
        assignees: Vec<String>,
        states: Vec<CommissionOutcome>,
    ) {
        let meta = parse_meta(&triggered(trigger)).expect(VALID_HEADER);
        assert_eq!(
            meta.triggers[1],
            Trigger::CommissionFinished { assignees, states }
        );
    }

    #[test_case(&named(&"a".repeat(MAX_NAME_BYTES), PROBE_DESCRIPTION); "the_longest_name")]
    #[test_case(&named(PROBE, &"d".repeat(MAX_DESCRIPTION_BYTES)); "the_longest_description")]
    #[test_case(&with(r#"limits: { cooldown: "24h", max_per_hour: 1 }"#); "the_longest_cooldown_and_lowest_rate")]
    #[test_case(&triggered(r#"{ kind: "idle", after: "24h" }"#); "the_longest_delay")]
    #[test_case(&triggered(r#"{ kind: "schedule", cron: "* * * * *" }"#); "every_minute")]
    #[test_case(&triggered(r#"{ kind: "schedule", cron: "59 23 * * *" }"#); "the_last_minute_of_the_day")]
    fn limits_are_inclusive(source: &str) {
        parse_meta(source).expect(VALID_HEADER);
    }

    #[test_case(r#"{ kind: "idle", after: "soon" }"#, "meta.triggers[1].after", EXPECTED_DURATION; "an_unreadable_delay")]
    #[test_case(r#"{ kind: "needs_input", after: "25h" }"#, "meta.triggers[1].after", WAIT_TOO_LONG; "a_delay_past_a_day")]
    #[test_case(r#"{ kind: "needs_input", inputs: [] }"#, "meta.triggers[1].inputs", EMPTY_LIST; "no_inputs")]
    #[test_case(r#"{ kind: "needs_input", inputs: ["plan", "plan"] }"#, "meta.triggers[1].inputs[1]", DUPLICATE_ENTRY; "a_repeated_input")]
    #[test_case(r#"{ kind: "goal_finished", verdicts: [] }"#, "meta.triggers[1].verdicts", EMPTY_LIST; "no_verdicts")]
    #[test_case(r#"{ kind: "message_received", audiences: [] }"#, "meta.triggers[1].audiences", EMPTY_LIST; "no_audiences")]
    #[test_case(r#"{ kind: "message_received", consume: true, admissions: ["queued", "held"] }"#, "meta.triggers[1].consume", CONSUME_NEEDS_QUEUED; "consuming_held_messages_too")]
    #[test_case(r#"{ kind: "message_received", consume: true, admissions: ["held"] }"#, "meta.triggers[1].consume", CONSUME_NEEDS_QUEUED; "consuming_only_held_messages")]
    #[test_case(r#"{ kind: "message_received", senders: ["ci-watcher"] }"#, "meta.triggers[1].senders[0]", INVALID_SENDER; "a_sender_without_at")]
    #[test_case(r#"{ kind: "message_received", senders: ["@worker*"] }"#, "meta.triggers[1].senders[0]", INVALID_SENDER; "a_wildcard_without_its_hyphen")]
    #[test_case(r#"{ kind: "message_received", senders: ["@CI"] }"#, "meta.triggers[1].senders[0]", INVALID_SENDER; "an_uppercase_sender")]
    #[test_case(r#"{ kind: "message_received", scripts: [""] }"#, "meta.triggers[1].scripts[0]", INVALID_LABEL; "an_empty_label")]
    #[test_case(r#"{ kind: "message_received", scripts: ["nightly\u200bci"] }"#, "meta.triggers[1].scripts[0]", INVALID_LABEL; "an_invisible_character_in_a_label")]
    #[test_case(r#"{ kind: "message_received", topics: ["ci.failures", "ci.failures"] }"#, "meta.triggers[1].topics[1]", DUPLICATE_ENTRY; "a_repeated_topic")]
    #[test_case(r#"{ kind: "work_finished", groups: ["Swarm"] }"#, "meta.triggers[1].groups[0]", INVALID_GROUP; "an_invalid_group")]
    #[test_case(r#"{ kind: "work_finished", states: [] }"#, "meta.triggers[1].states", EMPTY_LIST; "no_states")]
    #[test_case(r#"{ kind: "commission_finished", assignees: ["builder"] }"#, "meta.triggers[1].assignees[0]", INVALID_SENDER; "an_assignee_without_at")]
    #[test_case(r#"{ kind: "commission_finished", states: [] }"#, "meta.triggers[1].states", EMPTY_LIST; "no_commission_states")]
    #[test_case(r#"{ kind: "schedule", cron: "61 * * * *" }"#, "meta.triggers[1].cron", "cron \"61 * * * *\" holds a value out of its range"; "a_minute_out_of_range")]
    fn trigger_options_are_validated(trigger: &str, path: &str, reason: &str) {
        assert_eq!(rejection(&triggered(trigger)), at_path(path, reason));
    }

    #[test_case(r#"{ kind: "armed", after: "2m" }"#, "meta.triggers[1]: unknown field `after`"; "an_option_of_another_kind")]
    #[test_case(r#"{ kind: "idle", "for": "2m" }"#, "meta.triggers[1]: unknown field `for`"; "the_keyword_the_plan_renamed")]
    #[test_case(r#"{ kind: "sometimes" }"#, "meta.triggers[1]: unknown variant `sometimes`"; "an_unknown_kind")]
    #[test_case(r#"{ after: "2m" }"#, "meta.triggers[1]: missing field `kind`"; "no_kind")]
    #[test_case(r#"{ kind: "needs_input", inputs: ["typing"] }"#, "meta.triggers[1]: unknown variant `typing`"; "an_unknown_input")]
    #[test_case(r#"{ kind: "idle", after: 120 }"#, "meta.triggers[1]: invalid type: integer `120`"; "a_delay_without_a_unit")]
    #[test_case(r#"{ kind: "schedule", every: "1h" }"#, "meta.triggers[1]: unknown field `every`"; "the_retired_every_option")]
    #[test_case(r#"{ kind: "schedule" }"#, "meta.triggers[1]: missing field `cron`"; "no_cron")]
    fn trigger_shapes_are_checked(trigger: &str, prefix: &str) {
        let rejection = rejection(&triggered(trigger));
        assert!(rejection.starts_with(prefix), "{rejection}");
    }

    #[test_case(&named("Keep-Going", PROBE_DESCRIPTION), "meta.name", INVALID_NAME; "an_uppercase_name")]
    #[test_case(&named("keep--going", PROBE_DESCRIPTION), "meta.name", INVALID_NAME; "a_double_hyphen")]
    #[test_case(&named(&"a".repeat(MAX_NAME_BYTES + 1), PROBE_DESCRIPTION), "meta.name", INVALID_NAME; "a_name_past_the_limit")]
    #[test_case(&named(PROBE, "  "), "meta.description", BLANK_DESCRIPTION; "a_blank_description")]
    #[test_case(&named(PROBE, &"d".repeat(MAX_DESCRIPTION_BYTES + 1)), "meta.description", DESCRIPTION_TOO_LONG; "a_description_past_the_limit")]
    #[test_case(&script(r#"name: "probe", description: "Probe", triggers: []"#), "meta.triggers", TRIGGER_COUNT; "no_triggers")]
    #[test_case(&script(&format!(r#"name: "probe", description: "Probe", triggers: [{}]"#, repeated(ARMED, MAX_TRIGGERS + 1))), "meta.triggers", TRIGGER_COUNT; "a_trigger_past_the_limit")]
    #[test_case(&with(r#"limits: { cooldown: "a while" }"#), "meta.limits.cooldown", EXPECTED_DURATION; "an_unreadable_cooldown")]
    #[test_case(&with(r#"limits: { cooldown: "25h" }"#), "meta.limits.cooldown", WAIT_TOO_LONG; "a_cooldown_past_a_day")]
    #[test_case(&with("limits: { max_per_hour: 0 }"), "meta.limits.max_per_hour", PER_HOUR_RANGE; "a_zero_rate")]
    #[test_case(&with("limits: { max_per_hour: 601 }"), "meta.limits.max_per_hour", PER_HOUR_RANGE; "a_rate_past_the_cap")]
    #[test_case(&with("limits: { max_per_hour: -1 }"), "meta.limits.max_per_hour", PER_HOUR_RANGE; "a_negative_rate")]
    #[test_case(&with("limits: { max_turns_per_hour: 0 }"), "meta.limits.max_turns_per_hour", PER_HOUR_RANGE; "a_zero_turn_budget")]
    #[test_case(&with(r#"expires: "31d""#), "meta.expires", EXPIRES_RANGE; "an_expiry_past_30_days")]
    #[test_case(&with(r#"timezone: "Mars/Olympus_Mons""#), "meta.timezone", UNKNOWN_TIMEZONE; "an_unknown_zone")]
    fn header_fields_are_validated(source: &str, path: &str, reason: &str) {
        assert_eq!(rejection(source), at_path(path, reason));
    }

    #[test_case(&with("cron: true"), "meta: unknown field `cron`"; "an_unknown_key")]
    #[test_case(&script(&format!(r#"name: "probe", triggers: [{ARMED}]"#)), "meta: missing field `description`"; "no_description")]
    #[test_case(&with(r#"network: []"#), "meta: unknown field `network`"; "the_retired_network_key")]
    #[test_case(&with(r#"messaging: { reply: true }"#), "meta: unknown field `messaging`"; "the_retired_messaging_key")]
    #[test_case(&with("limits: { burst: 3 }"), "meta.limits: unknown field `burst`"; "an_unknown_limit")]
    #[test_case(&with(r#"args: { goals: { type: "list", "default": [] } }"#), "meta.args.goals: unknown field `default`"; "the_arg_keyword_the_plan_renamed")]
    fn header_shapes_are_checked(source: &str, prefix: &str) {
        let rejection = rejection(source);
        assert!(rejection.starts_with(prefix), "{rejection}");
    }

    #[test]
    fn a_source_past_the_limit_is_refused_unread() {
        let mut source = with("");
        source.push_str(&" ".repeat(MAX_SOURCE_BYTES));
        let refusal = MetaError::SourceTooLarge {
            bytes: source.len(),
        };
        assert_eq!(parse_meta(&source), Err(refusal));
    }

    #[test_case("const other = 1;\nexport const meta = {};"; "a_later_header")]
    #[test_case("const meta = {};"; "a_constant_header")]
    fn the_header_comes_first(source: &str) {
        assert_eq!(parse_meta(source), Err(MetaError::NotFirst));
    }

    #[test]
    fn the_header_holds_only_literals() {
        assert!(matches!(
            parse_meta(&with("timezone: zone")),
            Err(MetaError::Header(HeaderError::NonLiteral { .. }))
        ));
    }
}
