//! How an installed app is doing, read from its ledger, its bindings and the connections saved
//! now: one [`Health`] for the apps page's badge, and every [`Reason`] behind it.

use std::collections::BTreeMap;
use std::time::Duration;

use caudra_storage::apps::{AppActivity, AppError, OccurrenceStatus, RunRecord, RunStatus};
use caudra_storage::id::AppRunId;
use serde::Serialize;
use serde_json::{Value, json};

use crate::bindings::{Available, MCP_SERVICE, SESSION_SERVICE};
use crate::engine::{ErrorKind, ToolError};
use crate::invoke::{Apps, InvokeError, holds};
use crate::meta::AppMeta;
use crate::store::Revision;
use crate::triggers::BUDGET_WINDOW;

/// How long a trigger counts as limited after it last settled an occurrence as limited: the
/// rolling window its runs are budgeted in.
pub const LIMITED_WINDOW: Duration = BUDGET_WINDOW;
/// How long past its wall-time limit a run may stay started before whether it finished is
/// unknown: the server running it stopped, or its record was never written.
pub const STALL_GRACE: Duration = Duration::from_secs(60);
/// Why a run the user dismissed failed, and the occurrence it ran for with it.
pub const DISMISSED: &str =
    "Dismissed on the Apps page. Caudra does not know whether the run finished.";
const DISMISSED_AT: &str = "dismissed_at";
const OUTCOME_ERROR: &str = "error";
const ERROR_KIND: &str = "kind";
const EFFECT_OUTCOME: &str = "outcome";
const UNKNOWN: &str = "unknown";

/// How an app is doing. The variants are in precedence order: an app is as the first of them
/// any of its [`Reason`]s gives it, so `Failing` > `Unknown` > `NeedsConnection` > `Limited` >
/// `Paused` > `Ok`. A paused trigger gives `Paused` only while every trigger the app declares is
/// paused; with others running it is a note an `Ok` app may carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Health {
    /// Its newest finished run failed or was refused, or a trigger's newest occurrence did.
    Failing,
    /// Whether something it did took effect is unknown: a write through a connection that may
    /// have reached the service, or a run that never finished.
    Unknown,
    /// A role or messaging name it declares has no usable binding.
    NeedsConnection,
    /// A trigger spent its runs within [`LIMITED_WINDOW`].
    Limited,
    /// Every trigger it declares is paused.
    Paused,
    Ok,
}

/// One thing behind an app's [`Health`]. Unix milliseconds throughout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Reason {
    /// The newest finished run failed or was refused.
    RunFailed {
        run: String,
        tool: String,
        status: RunStatus,
        error: Option<ErrorKind>,
        finished_at: Option<u64>,
    },
    /// The newest occurrence of a trigger that left the queue failed or was refused before or
    /// in its run.
    TriggerFailed {
        trigger: String,
        status: OccurrenceStatus,
        detail: Option<String>,
        at: u64,
    },
    /// The newest finished run did something whose outcome is unknown.
    OutcomeUnknown {
        run: String,
        tool: String,
        finished_at: Option<u64>,
    },
    /// A run is still started long past its wall-time limit.
    RunStalled {
        run: String,
        tool: String,
        started_at: u64,
    },
    /// A role or messaging name has no binding that holds for the active revision.
    Unbound {
        role: String,
        service: String,
    },
    /// A role is bound to a connection that is no longer saved, or that signs in as another user
    /// than the one the role was granted for.
    ConnectionGone {
        role: String,
        service: String,
        connection: String,
        label: String,
    },
    /// A trigger settled an occurrence as limited.
    TriggerLimited {
        trigger: String,
        at: u64,
    },
    TriggerPaused {
        trigger: String,
        since: u64,
    },
}

impl Reason {
    pub fn health(&self) -> Health {
        match self {
            Self::RunFailed { .. } | Self::TriggerFailed { .. } => Health::Failing,
            Self::OutcomeUnknown { .. } | Self::RunStalled { .. } => Health::Unknown,
            Self::Unbound { .. } | Self::ConnectionGone { .. } => Health::NeedsConnection,
            Self::TriggerLimited { .. } => Health::Limited,
            Self::TriggerPaused { .. } => Health::Paused,
        }
    }
}

/// An app's health and its reasons, the weightiest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Assessment {
    pub health: Health,
    pub reasons: Vec<Reason>,
    /// When the assessment changes with nothing else happening, unix milliseconds: a run
    /// passes its stall limit, or a trigger's limited window ends.
    pub changes_at: Option<u64>,
}

/// What `assess` reads besides the ledger.
pub struct Context<'a> {
    /// The connections saved now; `None` when they could not be read, which checks no binding's
    /// connection.
    pub available: Option<&'a [Available]>,
    pub now_ms: u64,
    /// How long a run may stay started: the wall-time limit and [`STALL_GRACE`].
    pub stalled_after: Duration,
}

impl Context<'_> {
    /// Whether `run`, still started, is past its stall limit, so whether it finished is unknown.
    pub fn stalled(&self, run: &RunRecord) -> bool {
        self.now_ms.saturating_sub(run.started_at) > self.stall_ms()
    }

    fn stall_ms(&self) -> u64 {
        millis(self.stalled_after)
    }
}

impl Apps {
    /// What the ledger holds of each installed app at a glance, by name, counting the
    /// occurrences settled as limited over the [`LIMITED_WINDOW`] before `now_ms`. Blocks.
    pub fn activities(&self, now_ms: u64) -> Result<BTreeMap<String, AppActivity>, InvokeError> {
        let database = self.database();
        let mut activity = database.app_activity(None, limited_since(now_ms))?;
        Ok(database
            .app_installations()?
            .into_iter()
            .map(|installation| {
                let found = activity.remove(&installation.id).unwrap_or_default();
                (installation.name, found)
            })
            .collect())
    }

    /// What the ledger holds of the app `name` at a glance, as [`Apps::activities`]. Blocks.
    pub fn activity(&self, name: &str, now_ms: u64) -> Result<AppActivity, InvokeError> {
        let installation = self.installation(name)?;
        Ok(self
            .database()
            .app_activity(Some(installation.id), limited_since(now_ms))?
            .remove(&installation.id)
            .unwrap_or_default())
    }

    /// The bytes of every key and value the app `name` stores, which its state limit bounds.
    /// Blocks.
    pub fn state_usage(&self, name: &str) -> Result<u64, InvokeError> {
        let installation = self.installation(name)?;
        Ok(self.database().app_state_usage(installation.id)?)
    }

    /// How long a run may stay started before whether it finished is unknown.
    pub fn stalled_after(&self) -> Duration {
        self.limits().wall_time + STALL_GRACE
    }

    /// Finishes the app `name`'s run `run`, left started past [`Self::stalled_after`] at
    /// `now_ms`, as failed with its outcome unknown and dismissed, and the trigger occurrence it
    /// ran for as failed with it. Nothing retries either, and neither counts against the app's
    /// health any more. Blocks.
    pub fn dismiss_run(&self, name: &str, run: AppRunId, now_ms: u64) -> Result<(), InvokeError> {
        let installation = self.installation(name)?;
        let record = self
            .database()
            .app_run(installation.id, run)?
            .ok_or(AppError::RunNotFound(run))?;
        let context = Context {
            available: None,
            now_ms,
            stalled_after: self.stalled_after(),
        };
        if record.status == RunStatus::Started && !context.stalled(&record) {
            return Err(InvokeError::NotStalled { run });
        }
        let outcome = json!({
            OUTCOME_ERROR: ToolError {
                kind: ErrorKind::UnknownOutcome,
                message: DISMISSED.to_owned(),
                line: None,
                column: None,
            },
            DISMISSED_AT: now_ms,
        });
        Ok(self.database().dismiss_app_run(
            installation.id,
            run,
            &outcome.to_string(),
            DISMISSED,
        )?)
    }
}

fn limited_since(now_ms: u64) -> u64 {
    now_ms.saturating_sub(millis(LIMITED_WINDOW))
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// How the app whose active revision is `revision`, declaring `meta`, is doing by its `activity`,
/// which counted limited occurrences over [`LIMITED_WINDOW`].
pub fn assess(
    meta: &AppMeta,
    revision: &Revision,
    activity: &AppActivity,
    context: &Context,
) -> Assessment {
    let mut reasons = Vec::new();
    if let Some(run) = activity.finished.as_ref().filter(|run| !dismissed(run)) {
        let error = error_kind(run);
        match run.status {
            RunStatus::Failed | RunStatus::Refused if error != Some(ErrorKind::UnknownOutcome) => {
                reasons.push(Reason::RunFailed {
                    run: run.id.to_string(),
                    tool: run.tool.clone(),
                    status: run.status,
                    error,
                    finished_at: run.finished_at,
                });
            }
            _ if error == Some(ErrorKind::UnknownOutcome) || has_unknown_effect(run) => {
                reasons.push(Reason::OutcomeUnknown {
                    run: run.id.to_string(),
                    tool: run.tool.clone(),
                    finished_at: run.finished_at,
                });
            }
            _ => {}
        }
    }
    let declared = |trigger: &str| meta.trigger(trigger).is_some();
    reasons.extend(
        activity
            .latest
            .values()
            .filter(|occurrence| {
                declared(&occurrence.trigger)
                    && matches!(
                        occurrence.status,
                        OccurrenceStatus::Failed | OccurrenceStatus::Refused
                    )
                    && occurrence.detail.as_deref() != Some(DISMISSED)
            })
            .map(|occurrence| Reason::TriggerFailed {
                trigger: occurrence.trigger.clone(),
                status: occurrence.status,
                detail: occurrence.detail.clone(),
                at: occurrence.updated_at,
            }),
    );
    let mut changes_at = None;
    if let Some(run) = &activity.open {
        match context.stalled(run) {
            true => reasons.push(Reason::RunStalled {
                run: run.id.to_string(),
                tool: run.tool.clone(),
                started_at: run.started_at,
            }),
            false => changes_at = Some(after(run.started_at, context.stall_ms())),
        }
    }
    reasons.extend(unbound(meta, revision, activity));
    if let Some(available) = context.available {
        reasons.extend(
            activity
                .bindings
                .iter()
                .filter(|binding| {
                    binding.service != SESSION_SERVICE
                        && binding.service != MCP_SERVICE
                        && holds(binding, revision, meta)
                        && !available.iter().any(|saved| {
                            saved.id == binding.connection && saved.identity == binding.identity
                        })
                })
                .map(|binding| Reason::ConnectionGone {
                    role: binding.role.clone(),
                    service: binding.service.clone(),
                    connection: binding.connection.clone(),
                    label: binding.label.clone(),
                }),
        );
    }
    let limited = activity
        .limited
        .iter()
        .filter(|(trigger, _)| declared(trigger));
    let limited_until = limited
        .clone()
        .map(|(_, at)| after(*at, millis(LIMITED_WINDOW)))
        .min();
    changes_at = changes_at.into_iter().chain(limited_until).min();
    reasons.extend(limited.map(|(trigger, at)| Reason::TriggerLimited {
        trigger: trigger.clone(),
        at: *at,
    }));
    reasons.extend(
        activity
            .paused
            .iter()
            .filter(|(trigger, _)| declared(trigger))
            .map(|(trigger, since)| Reason::TriggerPaused {
                trigger: trigger.clone(),
                since: *since,
            }),
    );
    reasons.sort_by_key(Reason::health);
    let all_paused = !meta.triggers.is_empty()
        && meta
            .triggers
            .iter()
            .all(|trigger| activity.paused.contains_key(&trigger.name));
    Assessment {
        health: reasons
            .iter()
            .map(Reason::health)
            .find(|health| *health != Health::Paused || all_paused)
            .unwrap_or(Health::Ok),
        reasons,
        changes_at,
    }
}

/// The first instant past `span` after `at`, unix milliseconds.
fn after(at: u64, span: u64) -> u64 {
    at.saturating_add(span).saturating_add(1)
}

fn dismissed(run: &RunRecord) -> bool {
    run.outcome
        .as_deref()
        .and_then(|outcome| serde_json::from_str::<Value>(outcome).ok())
        .is_some_and(|outcome| outcome.get(DISMISSED_AT).is_some())
}

/// The roles and messaging names of `meta` with no binding that holds for `revision`.
fn unbound<'a>(
    meta: &'a AppMeta,
    revision: &'a Revision,
    activity: &'a AppActivity,
) -> impl Iterator<Item = Reason> + 'a {
    let bound = move |role: &str, service: &str| {
        activity.bindings.iter().any(|binding| {
            binding.role == role && binding.service == service && holds(binding, revision, meta)
        })
    };
    let roles = meta
        .uses
        .connections
        .iter()
        .map(|role| (role.name.as_str(), role.service.as_str()));
    let targets = meta
        .uses
        .message_targets()
        .iter()
        .map(|target| (target.as_str(), SESSION_SERVICE));
    let servers = meta
        .uses
        .mcp
        .iter()
        .map(|role| (role.name.as_str(), MCP_SERVICE));
    roles
        .chain(targets)
        .chain(servers)
        .filter(move |(role, service)| !bound(role, service))
        .map(|(role, service)| Reason::Unbound {
            role: role.to_owned(),
            service: service.to_owned(),
        })
}

fn error_kind(run: &RunRecord) -> Option<ErrorKind> {
    let outcome: Value = serde_json::from_str(run.outcome.as_deref()?).ok()?;
    serde_json::from_value(outcome.get(OUTCOME_ERROR)?.get(ERROR_KIND)?.clone()).ok()
}

fn has_unknown_effect(run: &RunRecord) -> bool {
    run.effects
        .as_deref()
        .and_then(|effects| serde_json::from_str::<Vec<Value>>(effects).ok())
        .is_some_and(|effects| {
            effects
                .iter()
                .any(|effect| effect.get(EFFECT_OUTCOME).and_then(Value::as_str) == Some(UNKNOWN))
        })
}

#[cfg(test)]
mod tests {
    use caudra_storage::apps::{AppBinding, OccurrenceKind, OccurrenceRecord, Principal};
    use caudra_storage::id::{AppId, AppRunId};
    use serde_json::json;
    use test_case::test_case;

    use super::*;
    use crate::meta::parse_app;

    const SOURCE: &str = r#"export const meta = {
  name: "watch",
  description: "Watches the tracker.",
  tools: { poll: { description: "Polls.", input: { type: "object" } } },
  triggers: { hourly: { schedule: { cron: "0 * * * *", timezone: "UTC" } } },
  uses: { connections: { tracker: "jira" } },
};
export async function poll(_input: {}, _ctx: AppContext) {}
export async function on_hourly(_event: ScheduleEvent, _ctx: AppContext) {}
"#;
    const DIGEST: &str = "digest";
    const TRIGGER: &str = "hourly";
    const GONE_TRIGGER: &str = "nightly";
    const ROLE: &str = "tracker";
    const SERVICE: &str = "jira";
    const CONNECTION: &str = "conn-1";
    const TOOL: &str = "poll";
    const OTHER_IDENTITY: &str = "bob";
    const NOW: u64 = 10_000_000;
    const STALLED_AFTER_MS: u64 = 90_000;
    const STALLED_AFTER: Duration = Duration::from_millis(STALLED_AFTER_MS);
    const AT: u64 = NOW - 1_000;

    #[derive(Clone, Copy)]
    enum Fact {
        TriggerFailed,
        RunUnknown,
        Unbound,
        Limited,
        Paused,
    }

    fn meta() -> AppMeta {
        parse_app(SOURCE).unwrap().meta
    }

    fn revision() -> Revision {
        Revision {
            digest: DIGEST.to_owned(),
            tree: DIGEST.to_owned(),
            published_at: 0,
            state_version: 0,
        }
    }

    fn run(status: RunStatus, outcome: Option<Value>, effects: Option<Value>) -> RunRecord {
        RunRecord {
            id: AppRunId::generate(),
            installation: AppId::generate(),
            revision: DIGEST.to_owned(),
            tool: TOOL.to_owned(),
            principal: Principal::Trigger,
            principal_id: Some(TRIGGER.to_owned()),
            status,
            input_digest: None,
            effects: effects.map(|effects| effects.to_string()),
            outcome: outcome.map(|outcome| outcome.to_string()),
            started_at: AT,
            finished_at: (status != RunStatus::Started).then_some(AT),
            occurrence: None,
        }
    }

    fn occurrence(status: OccurrenceStatus) -> OccurrenceRecord {
        OccurrenceRecord {
            id: 1,
            trigger: TRIGGER.to_owned(),
            kind: OccurrenceKind::Schedule,
            key: TRIGGER.to_owned(),
            scheduled_for: AT,
            status,
            detail: None,
            run: None,
            started_at: None,
            created_at: AT,
            updated_at: AT,
        }
    }

    fn bound() -> AppBinding {
        AppBinding {
            role: ROLE.to_owned(),
            service: SERVICE.to_owned(),
            connection: CONNECTION.to_owned(),
            label: CONNECTION.to_owned(),
            identity: String::new(),
            methods: Vec::new(),
            revision: DIGEST.to_owned(),
            granted_at: 0,
        }
    }

    fn saved() -> Vec<Available> {
        vec![Available {
            id: CONNECTION.to_owned(),
            service: SERVICE.to_owned(),
            label: CONNECTION.to_owned(),
            identity: String::new(),
        }]
    }

    fn activity(facts: &[Fact]) -> AppActivity {
        let mut activity = AppActivity {
            bindings: vec![bound()],
            ..AppActivity::default()
        };
        for fact in facts {
            match fact {
                Fact::TriggerFailed => {
                    activity
                        .latest
                        .insert(TRIGGER.to_owned(), occurrence(OccurrenceStatus::Failed));
                }
                Fact::RunUnknown => {
                    activity.finished = Some(run(
                        RunStatus::Completed,
                        None,
                        Some(json!([{ "kind": "connection", "outcome": "unknown" }])),
                    ));
                }
                Fact::Unbound => activity.bindings.clear(),
                Fact::Limited => {
                    activity.limited.insert(TRIGGER.to_owned(), AT);
                }
                Fact::Paused => {
                    activity.paused.insert(TRIGGER.to_owned(), AT);
                }
            }
        }
        activity
    }

    fn assessed(activity: &AppActivity, available: Option<&[Available]>) -> Assessment {
        assess(
            &meta(),
            &revision(),
            activity,
            &Context {
                available,
                now_ms: NOW,
                stalled_after: STALLED_AFTER,
            },
        )
    }

    #[test_case(&[], Health::Ok ; "nothing_wrong")]
    #[test_case(&[Fact::Paused, Fact::Limited, Fact::Unbound, Fact::RunUnknown, Fact::TriggerFailed], Health::Failing ; "failing_over_everything")]
    #[test_case(&[Fact::Paused, Fact::Limited, Fact::Unbound, Fact::RunUnknown], Health::Unknown ; "unknown_over_a_connection")]
    #[test_case(&[Fact::Paused, Fact::Limited, Fact::Unbound], Health::NeedsConnection ; "a_connection_over_limits")]
    #[test_case(&[Fact::Paused, Fact::Limited], Health::Limited ; "limited_over_paused")]
    #[test_case(&[Fact::Paused], Health::Paused ; "paused")]
    fn the_weightiest_reason_sets_the_health(facts: &[Fact], expected: Health) {
        let saved = saved();

        let assessment = assessed(&activity(facts), Some(&saved));

        assert_eq!(assessment.health, expected);
        assert_eq!(assessment.reasons.len(), facts.len());
        assert!(assessment.reasons.is_sorted_by_key(Reason::health));
    }

    #[test_case(RunStatus::Refused, json!({ "error": { "kind": "capability" } }), Health::Failing ; "refused")]
    #[test_case(RunStatus::Failed, json!({ "error": { "kind": "unknown_outcome" } }), Health::Unknown ; "failed_with_its_outcome_unknown")]
    #[test_case(RunStatus::Completed, json!({ "logs": [] }), Health::Ok ; "completed")]
    fn the_newest_finished_run_counts(status: RunStatus, outcome: Value, expected: Health) {
        let saved = saved();
        let activity = AppActivity {
            finished: Some(run(status, Some(outcome), None)),
            ..activity(&[])
        };

        assert_eq!(assessed(&activity, Some(&saved)).health, expected);
    }

    #[test_case(STALLED_AFTER_MS + 1, Health::Unknown ; "past_its_limit")]
    #[test_case(STALLED_AFTER_MS, Health::Ok ; "within_its_limit")]
    fn a_run_left_started_is_unknown_past_its_limit(started_ago: u64, expected: Health) {
        let saved = saved();
        let activity = AppActivity {
            open: Some(RunRecord {
                started_at: NOW - started_ago,
                ..run(RunStatus::Started, None, None)
            }),
            ..activity(&[])
        };

        assert_eq!(assessed(&activity, Some(&saved)).health, expected);
    }

    #[test_case(Some(&[]), Health::NeedsConnection ; "deleted")]
    #[test_case(None, Health::Ok ; "unreadable")]
    fn a_binding_to_a_connection_no_longer_saved_needs_one(
        available: Option<&[Available]>,
        expected: Health,
    ) {
        assert_eq!(assessed(&activity(&[]), available).health, expected);
    }

    #[test]
    fn a_trigger_failed_settles_failing_until_it_settles_otherwise() {
        let saved = saved();
        let failed = AppActivity {
            latest: BTreeMap::from([(TRIGGER.to_owned(), occurrence(OccurrenceStatus::Failed))]),
            ..activity(&[])
        };
        let completed = AppActivity {
            latest: BTreeMap::from([(TRIGGER.to_owned(), occurrence(OccurrenceStatus::Completed))]),
            ..activity(&[])
        };

        assert_eq!(assessed(&failed, Some(&saved)).health, Health::Failing);
        assert_eq!(assessed(&completed, Some(&saved)).health, Health::Ok);
    }

    #[test]
    fn a_trigger_published_away_counts_for_nothing() {
        let saved = saved();
        let mut activity = activity(&[]);
        activity.paused.insert(GONE_TRIGGER.to_owned(), AT);
        activity.limited.insert(GONE_TRIGGER.to_owned(), AT);

        assert_eq!(assessed(&activity, Some(&saved)).health, Health::Ok);
    }

    #[test]
    fn one_paused_trigger_of_two_is_a_note_not_the_health() {
        let saved = saved();
        let mut meta = meta();
        let mut other = meta.triggers[0].clone();
        other.name = GONE_TRIGGER.to_owned();
        meta.triggers.push(other);
        let context = Context {
            available: Some(&saved),
            now_ms: NOW,
            stalled_after: STALLED_AFTER,
        };

        let assessment = assess(&meta, &revision(), &activity(&[Fact::Paused]), &context);

        assert_eq!(assessment.health, Health::Ok);
        assert!(
            matches!(assessment.reasons[..], [Reason::TriggerPaused { .. }]),
            "{:?}",
            assessment.reasons
        );
    }

    #[test]
    fn a_dismissed_run_counts_for_nothing() {
        let saved = saved();
        let outcome = json!({ OUTCOME_ERROR: { ERROR_KIND: "unknown_outcome" }, DISMISSED_AT: AT });
        let mut dismissed = occurrence(OccurrenceStatus::Failed);
        dismissed.detail = Some(DISMISSED.to_owned());
        let activity = AppActivity {
            finished: Some(run(RunStatus::Failed, Some(outcome), None)),
            latest: BTreeMap::from([(TRIGGER.to_owned(), dismissed)]),
            ..activity(&[])
        };

        assert_eq!(assessed(&activity, Some(&saved)).health, Health::Ok);
    }

    #[test]
    fn a_connection_signing_in_as_another_user_needs_one() {
        let mut saved = saved();
        saved[0].identity = OTHER_IDENTITY.to_owned();

        assert_eq!(
            assessed(&activity(&[]), Some(&saved)).health,
            Health::NeedsConnection
        );
    }

    #[test]
    fn the_assessment_tells_when_time_alone_changes_it() {
        let saved = saved();
        let open = AppActivity {
            open: Some(RunRecord {
                started_at: AT,
                ..run(RunStatus::Started, None, None)
            }),
            ..activity(&[])
        };
        let limited = activity(&[Fact::Limited]);

        assert_eq!(
            assessed(&open, Some(&saved)).changes_at,
            Some(AT + STALLED_AFTER_MS + 1)
        );
        assert_eq!(
            assessed(&limited, Some(&saved)).changes_at,
            Some(AT + millis(LIMITED_WINDOW) + 1)
        );
        assert_eq!(assessed(&activity(&[]), Some(&saved)).changes_at, None);
    }
}
