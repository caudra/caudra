//! Triggers: what runs an app's handler without a chat. Only `caudra serve` drives them, through
//! the calls here, on a clock it passes in.
//!
//! An occurrence is recorded once, under a key unique per installation and trigger: the scheduled
//! instant of a schedule, the digest of what a webhook delivery signed. It carries the
//! definition of the trigger that recorded it, and runs only while that definition is still the
//! active one. A holder leases pending occurrences, and [`Apps::fire`] records the run as started
//! and the occurrence as started by it in one transaction, before the handler runs, while no
//! publish can change the active revision. The receipt commits in the transaction that finishes
//! the run with its state writes. A crash between the two leaves both started, an unknown
//! outcome nothing retries; a lease that ran out before its run started is leased again.
//!
//! A trigger runs at most `runs_per_hour` times in any rolling hour, counted when runs start; an
//! occurrence that would start one more settles as limited.
//!
//! Schedules pause while serve is stopped, and never reach back before their definition became
//! active. On the next pass, at most `catch_up` of the occurrences missed since the last one
//! recorded run, the latest of them; the one before those is recorded as skipped, standing for
//! every older one.
//!
//! A session a handler commissioned is recorded with the trigger whose handler did. When its
//! first turn ends, the commission is taken and an occurrence keyed by the session recorded in
//! one transaction, so `on_commission_finished` runs once for it, under the name of the trigger
//! that commissioned it: its run counts against that trigger's `runs_per_hour`, and settles as
//! limited past it. `on_commission_finished` opens no session, so no chain of commissions
//! outlasts a trigger's budget. A commission a stopped server left open is recorded as cancelled
//! when the next one starts.
//!
//! Before a run starts, and only once neither a pause nor the budget settled the occurrence, a
//! preflight checks the app's dependencies with its bindings, in the same transaction that would
//! start the run. Only a dependency that holds no longer until the user changes something keeps
//! it from starting; one this process merely saw fail lets the run go ahead and fail with its
//! cause. A schedule occurrence a dependency keeps from starting settles as refused, as the next
//! instant brings another. A webhook delivery or a commission's end is never sent again, so it
//! waits: it stays leased, the lease not counted against its attempts, until the lease runs out
//! or the caller releases it when what apps depend on changed, and it settles as refused only
//! once [`MAX_HOLD`] passed since it was recorded.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use caudra_storage::apps::{
    Admission, AppBinding, AppError, Budget, Claim, ClaimedOccurrence, CommissionEnd, HeldBack,
    LeaseTerms, NewOccurrence, OccurrenceKind, OccurrenceStatus, Principal, Resume, RunEnd,
    RunFinish, RunStart, Started, TriggerStart,
};
use caudra_storage::id::{AppId, AppRunId};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde::Serialize;
use serde_json::{Value, json};
use workcell_js_runtime::{canonical_json, sha256_hex};

use crate::engine::{Call, ErrorKind, Program, ToolError, execute};
use crate::health::{NEEDS_SETUP, Reason};
use crate::host::AppHost;
use crate::invoke::{Apps, Invocation, InvokeError, trigger_names};
use crate::meta::{
    AppMeta, COMMISSION_FINISHED, ToolSpec, TriggerKind, TriggerSpec, commission_tool, is_app_name,
};
use crate::schedule::{Cron, MS_PER_SECOND, resolve_timezone};
use crate::store::{Active, Revision, StoreError};
use crate::webhook::{self, Delivery, Unverified};

/// How long a holder keeps an occurrence it leased before another may lease it.
pub const LEASE: Duration = Duration::from_secs(300);
/// How often an occurrence may be leased before it fails.
pub const MAX_ATTEMPTS: u32 = 3;
/// The rolling window `runs_per_hour` counts run starts in.
pub const BUDGET_WINDOW: Duration = Duration::from_secs(3_600);
/// How long a webhook delivery or a commission's end waits for a dependency of its app before
/// it settles as refused.
pub const MAX_HOLD: Duration = Duration::from_secs(24 * 3_600);
const SCHEDULE: &str = "schedule";
const EVENT_KIND: &str = "kind";
const FIRED_AT: &str = "fired_at";
pub const SKIPPED: &str = "serve was not running when this and any earlier missed occurrence were due; only the latest ran";
pub const BEHIND: &str = "earlier runs were still going when this and any earlier missed occurrence were due; only the latest ran";
pub const LIMITED: &str = "the trigger started its most runs in an hour";
pub const NOT_PUBLISHED: &str = "the app has no active revision";
pub const TRIGGER_GONE: &str = "the active revision has no such trigger";
pub const REDEFINED: &str = "the trigger's definition changed after this occurrence was recorded";
pub const NO_FINISHED_HANDLER: &str = "the active revision exports no on_commission_finished";
pub const PAUSED: &str = "the trigger was paused";
pub const MISSED_WHILE_PAUSED: &str =
    "the trigger was paused when this and any earlier occurrence since its last were due";
pub const SPACE_PAUSED: &str = "the app's space is paused";
/// The most bytes of a commissioned session's last reply its finished event carries.
pub const MAX_REPLY_BYTES: usize = 16 * 1024;

/// Checks the dependencies of the app whose active revision is the one given, declaring the
/// meta given, with its bindings, before a trigger occurrence runs it: [`crate::health::preflight`]
/// with what the caller read of them.
pub type Preflight<'a> = dyn Fn(&AppMeta, &Revision, &[AppBinding]) -> Result<(), Vec<Reason>> + 'a;

/// How a commissioned session's first turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommissionOutcome {
    Completed,
    Failed,
    /// Stopped before it ended, by the user or by the server stopping.
    Cancelled,
}

impl CommissionOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

/// The text of a session's last reply, at most [`MAX_REPLY_BYTES`] of it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reply {
    text: String,
    truncated: bool,
}

impl Reply {
    /// Appends a chunk of the reply, past the bound only as far as a whole character fits.
    pub fn push(&mut self, chunk: &str) {
        let room = MAX_REPLY_BYTES - self.text.len();
        if chunk.len() <= room {
            self.text.push_str(chunk);
            return;
        }
        let end = chunk.floor_char_boundary(room);
        self.text.push_str(&chunk[..end]);
        self.truncated = true;
    }

    /// Starts a new reply, after the session did something other than write text.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }
}

/// How the scheduler bounds what triggers run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerPolicy {
    /// The most missed occurrences of one schedule that run after serve was stopped, the latest
    /// ones. At least one.
    pub catch_up: u32,
    /// The most runs of one trigger that start in [`BUDGET_WINDOW`]; the rest settle as limited.
    pub runs_per_hour: u32,
    /// How long a holder keeps an occurrence it leased before another may lease it.
    pub lease: Duration,
    /// How often an occurrence may be leased before it fails.
    pub max_attempts: u32,
}

impl TriggerPolicy {
    /// The policy `[apps]` sets, leased for [`LEASE`] and at most [`MAX_ATTEMPTS`] times.
    pub fn new(catch_up: u32, runs_per_hour: u32) -> Self {
        Self {
            catch_up,
            runs_per_hour,
            lease: LEASE,
            max_attempts: MAX_ATTEMPTS,
        }
    }

    fn budget(&self, now: u64) -> Budget {
        Budget {
            now,
            window_ms: millis_of(BUDGET_WINDOW),
            runs: self.runs_per_hour,
        }
    }
}

/// A trigger as `GET /api/apps` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TriggerView {
    pub name: String,
    pub kind: &'static str,
    /// When a schedule next fires, unix milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<u64>,
}

/// What a webhook delivery came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Received {
    /// Recorded to run, under this occurrence key.
    Accepted(String),
    /// An occurrence with this key was recorded already, so nothing new runs.
    Duplicate(String),
    /// The trigger started its most runs in the window, counting the occurrences waiting to run;
    /// nothing was recorded, so the sender may deliver again later.
    Limited,
    /// The trigger or its app is paused: recorded as skipped under this occurrence key, so
    /// nothing runs it, now or when that resumes.
    Paused(String),
}

/// Why a delivery was turned away. The server answers each but [`Unreceived::Failed`] the same
/// way, as an unknown hook.
#[derive(Debug, thiserror::Error)]
pub enum Unreceived {
    #[error("no active app has a webhook trigger of that name")]
    Unknown,
    #[error("the trigger's secret {0} is not set")]
    NoSecret(String),
    #[error(transparent)]
    Unverified(#[from] Unverified),
    /// The delivery verified and could not be recorded.
    #[error(transparent)]
    Failed(#[from] InvokeError),
}

/// What a pass over the schedules recorded.
#[derive(Debug, Default)]
pub struct Due {
    /// When the next schedule falls due, unix milliseconds.
    pub next: Option<u64>,
    /// The apps and triggers that recorded nothing, each beside the others that did.
    pub failures: Vec<TriggerFailure>,
}

/// One app, or one trigger of it, a pass could not record.
#[derive(Debug)]
pub struct TriggerFailure {
    pub app: String,
    pub trigger: Option<String>,
    pub error: String,
}

/// What firing a leased occurrence came to, when nothing failed.
#[derive(Debug)]
pub enum Fired {
    Ran(Invocation),
    /// The occurrence settled without a run, for `reason`.
    Settled {
        status: OccurrenceStatus,
        reason: &'static str,
    },
    /// The occurrence settled as failed before its run started, for `reason`.
    Failed(String),
    /// The occurrence settled as refused before its run started, as a dependency of the app does
    /// not hold: the detail recorded, starting with [`NEEDS_SETUP`].
    NeedsSetup(String),
    /// The occurrence waits for a dependency of the app that does not hold, still leased: the
    /// detail recorded, starting with [`NEEDS_SETUP`].
    Waiting(String),
    /// Another holder leased the occurrence since: nothing ran, and nothing was recorded.
    LeaseLost,
}

/// A schedule trigger of a revision, parsed once.
#[derive(Debug)]
pub(crate) struct Scheduled {
    name: String,
    definition: String,
    parsed: Result<(Cron, TimeZone), String>,
}

/// What starting an occurrence's run came to.
enum Opening {
    Begun(Box<Begun>),
    /// The occurrence settled without a run.
    Settled(Fired),
}

/// A started run, ready for its handler.
struct Begun {
    run: AppRunId,
    installation: AppId,
    revision: String,
    state_version: u64,
    program: Arc<Program>,
    tool: ToolSpec,
    event: Value,
    bindings: Vec<AppBinding>,
}

/// What a schedule trigger's handler receives.
pub(crate) fn schedule_event(trigger: &str, scheduled_for: u64) -> Value {
    json!({ EVENT_KIND: SCHEDULE, "trigger": trigger, "scheduled_for": scheduled_for })
}

/// What `on_commission_finished` receives: the trigger whose handler commissioned `session`,
/// how its first turn ended, and the text of its last reply, which came from the session.
pub(crate) fn commission_event(
    trigger: &str,
    session: &str,
    outcome: CommissionOutcome,
    reply: Option<&Reply>,
) -> Value {
    let reply = reply.filter(|reply| !reply.is_empty()).map(
        |reply| json!({ "text": reply.text, "truncated": reply.truncated, "untrusted": true }),
    );
    json!({
        EVENT_KIND: COMMISSION_FINISHED,
        "trigger": trigger,
        "session": session,
        "outcome": outcome.as_str(),
        "reply": reply,
    })
}

/// What a commission occurrence holds it to: nothing a revision defines.
fn commission_definition() -> String {
    canonical_json(&json!({ EVENT_KIND: OccurrenceKind::Commission.as_str() }))
}

/// What an occurrence of `trigger` holds it to: its kind, and for a schedule its expression and
/// zone, for a webhook its secret's name and scheme. A handler's code is no part of it.
pub fn definition(trigger: &TriggerSpec) -> String {
    let defined = match &trigger.kind {
        TriggerKind::Schedule { cron, timezone } => {
            json!({ EVENT_KIND: SCHEDULE, "cron": cron, "timezone": timezone })
        }
        TriggerKind::Webhook { secret, scheme } => {
            json!({ EVENT_KIND: trigger.kind.as_str(), "secret": secret, "scheme": scheme.as_str() })
        }
    };
    canonical_json(&defined)
}

/// The definitions of `meta`'s triggers, by name.
pub fn definitions(meta: &AppMeta) -> BTreeMap<String, String> {
    meta.triggers
        .iter()
        .map(|trigger| (trigger.name.clone(), definition(trigger)))
        .collect()
}

pub(crate) fn scheduled(meta: &AppMeta) -> Vec<Scheduled> {
    meta.triggers
        .iter()
        .filter_map(|trigger| {
            Some(Scheduled {
                name: trigger.name.clone(),
                definition: definition(trigger),
                parsed: parse_schedule(trigger)?,
            })
        })
        .collect()
}

/// The triggers of `meta`, with when each schedule next fires after `now_ms`.
pub fn trigger_views(meta: &AppMeta, now_ms: u64) -> Vec<TriggerView> {
    meta.triggers
        .iter()
        .map(|trigger| TriggerView {
            name: trigger.name.clone(),
            kind: trigger.kind.as_str(),
            next: parse_schedule(trigger)
                .and_then(Result::ok)
                .and_then(|(cron, tz)| next_due(&cron, &tz, now_ms)),
        })
        .collect()
}

impl Apps {
    /// Records the occurrences of every active schedule due at `now_ms` and not recorded yet, but
    /// those of paused triggers, and answers when the next one falls due. A missed occurrence
    /// older than `running_since`, when this server started, was missed while no server ran. One
    /// app or trigger that cannot be recorded is reported beside the others. Blocks.
    pub fn record_due(
        &self,
        now_ms: u64,
        running_since: u64,
        policy: &TriggerPolicy,
    ) -> Result<Due, InvokeError> {
        let installations = self.database().app_installations()?;
        let mut due = Due::default();
        for installation in installations {
            let recorded = self
                .store()
                .activations(&installation.name)
                .map_err(InvokeError::from);
            let schedules = recorded.and_then(|active| {
                active
                    .map(|active| Ok((self.schedules(&active.revision)?, active)))
                    .transpose()
            });
            let (schedules, active) = match schedules {
                Ok(Some(found)) => found,
                Ok(None) => continue,
                Err(error) => {
                    due.failures.push(TriggerFailure {
                        app: installation.name,
                        trigger: None,
                        error: error.to_string(),
                    });
                    continue;
                }
            };
            for scheduled in schedules.iter() {
                let recorded = scheduled.parsed.clone().and_then(|(cron, tz)| {
                    let paused = self
                        .database()
                        .app_trigger_paused(installation.id, &scheduled.name)
                        .map_err(|error| error.to_string())?;
                    if paused {
                        return Ok(None);
                    }
                    let after = active.since(&scheduled.name, &scheduled.definition);
                    self.record_schedule(
                        installation.id,
                        scheduled,
                        (&cron, &tz),
                        after,
                        (now_ms, running_since),
                        policy,
                    )
                    .map_err(|error| error.to_string())?;
                    Ok(next_due(&cron, &tz, now_ms))
                });
                match recorded {
                    Ok(next) => {
                        due.next = match (due.next, next) {
                            (Some(earlier), Some(next)) => Some(earlier.min(next)),
                            (earlier, next) => earlier.or(next),
                        }
                    }
                    Err(error) => due.failures.push(TriggerFailure {
                        app: installation.name.clone(),
                        trigger: Some(scheduled.name.clone()),
                        error,
                    }),
                }
            }
        }
        Ok(due)
    }

    /// Records the occurrences of one schedule missed after `activated` and its last recorded
    /// one, up to `(now, running_since)`.
    fn record_schedule(
        &self,
        app: AppId,
        scheduled: &Scheduled,
        (cron, tz): (&Cron, &TimeZone),
        activated: u64,
        (now_ms, running_since): (u64, u64),
        policy: &TriggerPolicy,
    ) -> Result<(), InvokeError> {
        let cursor = self
            .database()
            .app_occurrence_cursor(app, &scheduled.name)?
            .map_or(activated, |cursor| cursor.max(activated));
        let after = seconds(cursor);
        let mut missed = Vec::new();
        let mut at = seconds(now_ms);
        let older = loop {
            match cron.latest_at_or_before(tz, at) {
                Some(due) if due > after => {
                    if missed.len() >= policy.catch_up.max(1) as usize {
                        break Some(millis(due));
                    }
                    missed.push(millis(due));
                    at = due - 1;
                }
                _ => break None,
            }
        };
        let skipped = older.map(|older| {
            let reason = match older < running_since {
                true => SKIPPED,
                false => BEHIND,
            };
            (older, OccurrenceStatus::Skipped, Some(reason))
        });
        let pending = missed
            .into_iter()
            .rev()
            .map(|due| (due, OccurrenceStatus::Pending, None));
        let found: Vec<_> = skipped
            .into_iter()
            .chain(pending)
            .map(|(due, status, detail)| {
                let event = (status == OccurrenceStatus::Pending)
                    .then(|| schedule_event(&scheduled.name, due).to_string());
                (due, status, detail, occurrence_key(due), event)
            })
            .collect();
        if found.is_empty() {
            return Ok(());
        }
        let occurrences: Vec<NewOccurrence> = found
            .iter()
            .map(|(due, status, detail, key, event)| NewOccurrence {
                installation: app,
                trigger: &scheduled.name,
                kind: OccurrenceKind::Schedule,
                definition: &scheduled.definition,
                key,
                scheduled_for: *due,
                status: *status,
                event: event.as_deref(),
                detail: *detail,
            })
            .collect();
        self.database()
            .record_app_schedule(app, &scheduled.name, &occurrences)?;
        Ok(())
    }

    /// Verifies a delivery to the webhook trigger `trigger` of the app `name` with the secret
    /// the trigger names, which `host` resolves, the way the trigger's scheme signs, and records
    /// it to run, or as skipped while `paused` says why nothing of the app runs or the trigger
    /// itself is paused. A delivery signed before is a duplicate, whatever the budget. A delivery
    /// to no hook is checked against a stand-in key, so it takes as long as one to a hook. Blocks.
    pub fn receive_webhook(
        &self,
        name: &str,
        trigger: &str,
        delivery: &Delivery<'_>,
        policy: &TriggerPolicy,
        host: &dyn AppHost,
        paused: Option<&str>,
    ) -> Result<Received, Unreceived> {
        let unknown = |refusal| {
            webhook::check_miss(delivery);
            Err(refusal)
        };
        if !is_app_name(name) {
            return unknown(Unreceived::Unknown);
        }
        let Some(installed) = self.active(name)? else {
            return unknown(Unreceived::Unknown);
        };
        let Some(spec) = installed.meta.trigger(trigger) else {
            return unknown(Unreceived::Unknown);
        };
        let TriggerKind::Webhook { secret, scheme } = &spec.kind else {
            return unknown(Unreceived::Unknown);
        };
        let Ok(value) = host.secret(secret) else {
            return unknown(Unreceived::NoSecret(secret.clone()));
        };
        let key = webhook::verify(*scheme, value.expose().as_bytes(), delivery)?;
        let app = self.installation(name)?.id;
        let event = webhook::event(trigger, delivery).to_string();
        let admission = self
            .database()
            .admit_app_delivery(
                NewOccurrence {
                    installation: app,
                    trigger,
                    kind: OccurrenceKind::Webhook,
                    definition: &definition(spec),
                    key: &key,
                    scheduled_for: delivery.received_at,
                    status: OccurrenceStatus::Pending,
                    event: Some(&event),
                    detail: paused,
                },
                &policy.budget(delivery.received_at),
                PAUSED,
            )
            .map_err(InvokeError::from)?;
        Ok(match admission {
            Admission::Accepted => Received::Accepted(key),
            Admission::Duplicate => Received::Duplicate(key),
            Admission::Limited => Received::Limited,
            Admission::Paused => Received::Paused(key),
        })
    }

    /// Leases up to `limit` occurrences waiting to run to `holder`. Blocks.
    pub fn claim(
        &self,
        holder: &str,
        now_ms: u64,
        policy: &TriggerPolicy,
        limit: usize,
    ) -> Result<Claim, InvokeError> {
        Ok(self.database().claim_app_occurrences(
            &LeaseTerms {
                holder,
                now: now_ms,
                lease_ms: millis_of(policy.lease),
                max_attempts: policy.max_attempts,
            },
            limit,
        )?)
    }

    /// Makes every occurrence `holder` holds back for a dependency leasable again at `now_ms`,
    /// once what apps depend on changed. How many. Blocks.
    pub fn release_held_back(&self, holder: &str, now_ms: u64) -> Result<usize, InvokeError> {
        Ok(self
            .database()
            .release_held_back_app_occurrences(holder, now_ms)?)
    }

    /// Deletes settled schedule occurrences scheduled and started before `before_ms`, but the
    /// latest of each trigger, which the next pass counts from. Deliveries stay, so a replay is
    /// always a duplicate. Blocks.
    pub fn prune_occurrences(&self, before_ms: u64) -> Result<usize, InvokeError> {
        Ok(self.database().prune_app_occurrences(before_ms)?)
    }

    /// Records that a handler of `app`'s `trigger` commissioned `session`, so the end of its
    /// first turn runs the app's `on_commission_finished`, or, should no server see it end, the
    /// next server's [`Self::abandon_commissions`] does. Record it before the session takes its
    /// prompt. Blocks.
    pub fn commissioned(&self, app: &str, trigger: &str, session: &str) -> Result<(), InvokeError> {
        let app = self.installation(app)?.id;
        self.database()
            .record_app_commission(app, trigger, session)?;
        Ok(())
    }

    /// Records, once, the occurrence that runs `on_commission_finished` for `session`'s first
    /// turn ending at `now_ms` with `outcome` and `reply`, or as skipped while `paused` says why
    /// nothing of the app runs or the trigger that commissioned the session is paused. Whether
    /// `session` was a commission whose end was not recorded yet. Its run counts against the
    /// budget of that trigger. Blocks.
    pub fn commission_finished(
        &self,
        session: &str,
        outcome: CommissionOutcome,
        reply: Option<&Reply>,
        paused: Option<&str>,
        now_ms: u64,
    ) -> Result<bool, InvokeError> {
        let end = CommissionEnd {
            session,
            definition: &commission_definition(),
            at: now_ms,
            detail: paused,
            paused: PAUSED,
        };
        Ok(self.database().finish_app_commission(&end, |trigger| {
            commission_event(trigger, session, outcome, reply).to_string()
        })?)
    }

    /// Records every commission whose end no server saw, which a server stopping left open, as
    /// cancelled at `now_ms`. Call it only before this server commissions anything. How many.
    /// Blocks.
    pub fn abandon_commissions(&self, now_ms: u64) -> Result<usize, InvokeError> {
        let open = self.database().open_app_commissions()?;
        let mut abandoned = 0;
        for session in open {
            abandoned += usize::from(self.commission_finished(
                &session,
                CommissionOutcome::Cancelled,
                None,
                None,
                now_ms,
            )?);
        }
        Ok(abandoned)
    }

    /// Runs the handler of an occurrence `holder` leased on the app's active revision, with
    /// exactly the grants its bindings hold, as the trigger. An occurrence whose app or trigger
    /// is gone, or whose trigger is defined otherwise now, settles as skipped instead, and one
    /// past the trigger's budget as limited. The run starts while no publish can change the
    /// active revision. When `denied` names a reason to refuse the handler with its event, the
    /// run is recorded as refused with that reason and nothing runs. Before the run starts, once
    /// neither a pause nor the budget settled the occurrence, `preflight` checks the app's
    /// dependencies with its bindings, reading only what the caller read before: when one does
    /// not hold, no run starts or counts against the budget, and the occurrence settles as
    /// refused or waits, naming the first, as the module says. Blocks for the whole call.
    pub fn fire(
        &self,
        occurrence: &ClaimedOccurrence,
        holder: &str,
        policy: &TriggerPolicy,
        host: &dyn AppHost,
        denied: &dyn Fn(&ToolSpec, &Value) -> Option<String>,
        preflight: &Preflight,
    ) -> Result<Fired, InvokeError> {
        if let Some(revision) = self.store().active(&occurrence.app)? {
            self.program(&revision)?;
        }
        let begun = self.store().while_active(&occurrence.app, |active| {
            self.begin(occurrence, holder, policy, host, preflight, active)
        })?;
        let begun = match begun {
            Opening::Begun(begun) => begun,
            Opening::Settled(fired) => return Ok(fired),
        };
        if let Some(reason) = denied(&begun.tool, &begun.event) {
            let error = ToolError::new(ErrorKind::Capability, reason);
            self.database().finish_app_run(
                begun.run,
                RunFinish {
                    status: RunEnd::Refused,
                    effects: None,
                    outcome: Some(json!({ "error": error }).to_string()),
                    writes: Vec::new(),
                    state_version: begun.state_version,
                },
                self.limits().state_bytes,
            )?;
            return Err(InvokeError::Failed {
                run: begun.run,
                error,
            });
        }
        let execution = execute(Call {
            program: &begun.program,
            tool: &begun.tool,
            input: begun.event,
            committed: self.stored(begun.installation),
            host,
            limits: self.limits(),
            bindings: &begun.bindings,
            handler: true,
        });
        self.finish(begun.run, begun.revision, begun.state_version, execution)
            .map(Fired::Ran)
    }

    /// Settles an occurrence `holder` leased as skipped for `reason`, without a run. Blocks.
    pub fn skip(
        &self,
        occurrence: &ClaimedOccurrence,
        holder: &str,
        reason: &'static str,
    ) -> Result<Fired, InvokeError> {
        let status = OccurrenceStatus::Skipped;
        let held = self
            .database()
            .settle_app_occurrence(occurrence.id, holder, status, reason)?;
        Ok(match held {
            true => Fired::Settled { status, reason },
            false => Fired::LeaseLost,
        })
    }

    /// Pauses the app's `trigger`, or every trigger of its active revision. A paused schedule
    /// records nothing, and an occurrence of the trigger that would run settles as skipped,
    /// webhook deliveries and the ends of commissions among them. How many it paused. Blocks.
    pub fn pause(&self, name: &str, trigger: Option<&str>) -> Result<usize, InvokeError> {
        let installation = self.installation(name)?;
        let meta = self.active_meta(name)?;
        let names = chosen_triggers(&meta, trigger)?;
        Ok(self
            .database()
            .pause_app_triggers(installation.id, &names, PAUSED)?)
    }

    /// Resumes the app's `trigger`, or every trigger of its active revision, at `now_ms`. A
    /// schedule catches up on nothing it missed while paused: the latest instant it missed is
    /// recorded as skipped with the resume, which its next pass counts from. How many it
    /// resumed. Blocks.
    pub fn resume(
        &self,
        name: &str,
        trigger: Option<&str>,
        now_ms: u64,
    ) -> Result<usize, InvokeError> {
        let installation = self.installation(name)?;
        let active = self
            .store()
            .activations(name)?
            .ok_or_else(|| StoreError::NotPublished(name.to_owned()))?;
        let meta = self.meta(&active.revision)?;
        let names = chosen_triggers(&meta, trigger)?;
        let schedules = self.schedules(&active.revision)?;
        let mut missed = Vec::new();
        for scheduled in schedules.iter() {
            let Ok((cron, tz)) = &scheduled.parsed else {
                continue;
            };
            if !names.contains(&scheduled.name.as_str()) {
                continue;
            }
            let since = active.since(&scheduled.name, &scheduled.definition);
            let cursor = self
                .database()
                .app_occurrence_cursor(installation.id, &scheduled.name)?
                .map_or(since, |cursor| cursor.max(since));
            if let Some(due) = cron
                .latest_at_or_before(tz, seconds(now_ms))
                .map(millis)
                .filter(|due| *due > cursor)
            {
                missed.push((scheduled, occurrence_key(due), due));
            }
        }
        let resumed: Vec<Resume> = names
            .iter()
            .map(|trigger| Resume {
                trigger,
                missed: missed
                    .iter()
                    .find(|(scheduled, _, _)| scheduled.name == *trigger)
                    .map(|(scheduled, key, due)| NewOccurrence {
                        installation: installation.id,
                        trigger,
                        kind: OccurrenceKind::Schedule,
                        definition: &scheduled.definition,
                        key,
                        scheduled_for: *due,
                        status: OccurrenceStatus::Skipped,
                        event: None,
                        detail: Some(MISSED_WHILE_PAUSED),
                    }),
            })
            .collect();
        Ok(self
            .database()
            .resume_app_triggers(installation.id, &resumed)?)
    }

    fn active_meta(&self, name: &str) -> Result<Arc<AppMeta>, InvokeError> {
        self.active(name)?
            .map(|installed| installed.meta)
            .ok_or_else(|| StoreError::NotPublished(name.to_owned()).into())
    }

    /// Starts the run of `occurrence` on `active`, or settles the occurrence without one.
    fn begin(
        &self,
        occurrence: &ClaimedOccurrence,
        holder: &str,
        policy: &TriggerPolicy,
        host: &dyn AppHost,
        preflight: &Preflight,
        active: Option<Active>,
    ) -> Result<Opening, InvokeError> {
        let skip = |reason| self.skip(occurrence, holder, reason).map(Opening::Settled);
        let Some(active) = active else {
            return skip(NOT_PUBLISHED);
        };
        let program = self.program(&active.revision)?;
        let (tool, schedule) = match occurrence.kind {
            OccurrenceKind::Commission if program.meta().commission_finished => {
                (commission_tool(), false)
            }
            OccurrenceKind::Commission => return skip(NO_FINISHED_HANDLER),
            OccurrenceKind::Schedule | OccurrenceKind::Webhook => {
                let Some(trigger) = program.meta().trigger(&occurrence.trigger) else {
                    return skip(TRIGGER_GONE);
                };
                if definition(trigger) != occurrence.definition {
                    return skip(REDEFINED);
                }
                let schedule = matches!(trigger.kind, TriggerKind::Schedule { .. });
                (trigger.tool(), schedule)
            }
        };
        let installation = self.installation(&occurrence.app)?;
        let bindings = self.bindings_for(&active.revision, program.meta(), installation.id)?;
        let unmet = preflight(program.meta(), &active.revision, &bindings)
            .err()
            .and_then(|reasons| reasons.into_iter().next())
            .map(|first| format!("{NEEDS_SETUP}{first}"));
        let now = host.now_ms();
        let held_back = unmet.as_deref().map(|detail| HeldBack {
            detail,
            wait: !schedule && now.saturating_sub(occurrence.scheduled_for) < millis_of(MAX_HOLD),
        });
        let state_version = match self.settle_state_version(&installation, &active.revision) {
            Ok(version) => version,
            Err(error) => {
                let reason = error.to_string();
                let held = self.database().settle_app_occurrence(
                    occurrence.id,
                    holder,
                    OccurrenceStatus::Failed,
                    &reason,
                )?;
                return Ok(Opening::Settled(match held {
                    true => Fired::Failed(reason),
                    false => Fired::LeaseLost,
                }));
            }
        };
        let mut event: Value = occurrence
            .event
            .as_deref()
            .and_then(|event| serde_json::from_str(event).ok())
            .unwrap_or_else(|| json!({}));
        if schedule {
            event[FIRED_AT] = json!(now);
        }
        let input_digest = sha256_hex(&[canonical_json(&event).as_bytes()]);
        let started = self.database().begin_app_trigger_run(
            RunStart {
                installation: installation.id,
                revision: &active.revision.digest,
                tool: &tool.name,
                principal: Principal::Trigger,
                principal_id: Some(&occurrence.trigger),
                input_digest: Some(&input_digest),
            },
            &TriggerStart {
                occurrence: occurrence.id,
                holder,
                budget: policy.budget(now),
                limited: LIMITED,
                paused: PAUSED,
                held_back,
            },
        );
        let detail = || unmet.clone().unwrap_or_default();
        let run = match started {
            Ok(Started::Run(run)) => run,
            Ok(Started::Limited) => {
                return Ok(Opening::Settled(Fired::Settled {
                    status: OccurrenceStatus::Limited,
                    reason: LIMITED,
                }));
            }
            Ok(Started::Paused) => {
                return Ok(Opening::Settled(Fired::Settled {
                    status: OccurrenceStatus::Skipped,
                    reason: PAUSED,
                }));
            }
            Ok(Started::Refused) => return Ok(Opening::Settled(Fired::NeedsSetup(detail()))),
            Ok(Started::Waiting) => return Ok(Opening::Settled(Fired::Waiting(detail()))),
            Err(AppError::LeaseLost(_)) => return Ok(Opening::Settled(Fired::LeaseLost)),
            Err(error) => return Err(error.into()),
        };
        Ok(Opening::Begun(Box::new(Begun {
            run,
            installation: installation.id,
            revision: active.revision.digest,
            state_version,
            program,
            tool,
            event,
            bindings,
        })))
    }
}

/// `trigger` of `meta`, or each of its triggers.
fn chosen_triggers<'a>(
    meta: &'a AppMeta,
    trigger: Option<&str>,
) -> Result<Vec<&'a str>, InvokeError> {
    let Some(trigger) = trigger else {
        return Ok(trigger_names(meta));
    };
    meta.trigger(trigger)
        .map(|spec| vec![spec.name.as_str()])
        .ok_or_else(|| InvokeError::UnknownTrigger {
            app: meta.name.clone(),
            trigger: trigger.to_owned(),
        })
}

/// The schedule of `trigger`, parsed, or why it does not parse; `None` for a webhook.
fn parse_schedule(trigger: &TriggerSpec) -> Option<Result<(Cron, TimeZone), String>> {
    let TriggerKind::Schedule { cron, timezone } = &trigger.kind else {
        return None;
    };
    Some(
        cron.parse::<Cron>()
            .map_err(|error| error.to_string())
            .and_then(|cron| {
                let tz =
                    resolve_timezone(timezone.as_deref()).map_err(|error| error.to_string())?;
                Ok((cron, tz))
            }),
    )
}

fn next_due(cron: &Cron, tz: &TimeZone, now_ms: u64) -> Option<u64> {
    let next = cron.next_after(tz, seconds(now_ms))?;
    u64::try_from(next).ok()?.checked_mul(MS_PER_SECOND)
}

/// The occurrence key of a scheduled instant: the instant in RFC 3339, UTC.
fn occurrence_key(scheduled_for: u64) -> String {
    i64::try_from(scheduled_for)
        .ok()
        .and_then(|ms| Timestamp::from_millisecond(ms).ok())
        .map_or_else(|| scheduled_for.to_string(), |instant| instant.to_string())
}

fn millis_of(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn seconds(ms: u64) -> i64 {
    i64::try_from(ms / MS_PER_SECOND).unwrap_or(i64::MAX)
}

fn millis(seconds: i64) -> u64 {
    u64::try_from(seconds)
        .unwrap_or_default()
        .saturating_mul(MS_PER_SECOND)
}
