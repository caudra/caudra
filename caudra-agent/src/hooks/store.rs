//! One session's hook persistence, behind a dedicated thread. The thread owns its own
//! `SessionDatabase` connection to `caudra.db` and drains jobs in order, so every awaiting caller
//! sees writes land in the sequence they were issued and the async executor never blocks on
//! SQLite. Reads come back as the `caudra_hooks` read model.

use std::fmt;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use caudra_hooks::event::TurnOutcome;
use caudra_hooks::host::{ActionKind, DeliveryMode};
use caudra_hooks::limits::{ActingMarks, DeliveryBackoff, TurnWindow, UnattendedTurns};
use caudra_hooks::meta::TriggerKind;
use caudra_hooks::request::HookError;
use caudra_hooks::snapshot::{
    ActionRow, ActionStatus, ArmOrigin, BindingView, ErrorView, FiringDetail, FiringStatus,
    FiringSummary, HookDetail, OutboxItem, PauseLatch, PauseSource, SessionControls, StateOutcome,
    StateView, request_summary,
};
use caudra_hooks::spec::HookSpec;
use caudra_storage::hooks::{
    FiringError, FiringFinished, HOOK_ACTION_FINISHED, HOOK_FIRING_FINISHED,
    HOOK_FIRING_NOT_WAITING, HookActionEnd, HookActionKind, HookActionStatus, HookActionSummary,
    HookArming, HookBindingRow, HookDelivery, HookEventSeen, HookFiringEnd, HookFiringStatus,
    HookFiringSummary, HookMarks, HookOrigin, HookStartup, HookStateOutcome, HookTrigger,
    NewHookAction, NewHookFiring,
};
use caudra_storage::id::SessionId;
use caudra_storage::sessions::{
    SessionDatabase, SessionError, StoredDeliveryBackoff, StoredHookControls, StoredPauseLatch,
    StoredPauseSource, StoredTurnWindow, StoredUnattendedTurns,
};
use caudra_storage::{StateDir, StorageError};
use serde_json::Value;
use tracing::warn;

use super::authorization::ArmAuthorization;

const THREAD_NAME: &str = "hook-store";
/// The refusals storage gives a firing or action that already moved past waiting.
const NOT_WAITING_REFUSALS: [&str; 3] = [
    HOOK_FIRING_NOT_WAITING,
    HOOK_FIRING_FINISHED,
    HOOK_ACTION_FINISHED,
];

type Job = Box<dyn FnOnce(&Worker) + Send>;

enum Command {
    Run(Job),
    Shutdown,
}

struct Worker {
    database: SessionDatabase,
    session_id: SessionId,
}

/// Cloneable handle to the storage thread. Dropping every handle without
/// [`Self::shutdown`] still ends the thread once its queue drains.
#[derive(Clone)]
pub struct HookStore {
    commands: flume::Sender<Command>,
    thread: Arc<Mutex<Option<JoinHandle<()>>>>,
}

/// A binding as the runtime restores it: what the inspector shows, plus the marks that carry
/// limits, schedules and the `work_finished` cursor across restarts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindingRecord {
    pub binding: BindingView,
    /// The digest of the spec the binding arms.
    pub digest: String,
    pub state: StateView,
    pub limiter: ActingMarks,
    pub schedule: Value,
    pub work_cursor: Value,
    /// How the arming was authorized, `None` when the stored record no longer reads as one.
    pub authorization: Option<ArmAuthorization>,
}

/// Marks to save; `None` keeps the stored one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BindingMarks {
    pub limiter: Option<ActingMarks>,
    pub schedule: Option<Value>,
    pub work_cursor: Option<Value>,
}

/// A firing still waiting when its session stopped, with the event to queue again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingFiring {
    pub firing: FiringSummary,
    /// Tagged JSON; a cut event is only a preview of it.
    pub event: Value,
    pub event_cut: bool,
}

/// A delivery waiting in the outbox, with the request it delivers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedDelivery {
    pub item: OutboxItem,
    pub request: Value,
    pub request_cut: bool,
    pub finished: bool,
    pub done_reason: Option<String>,
    /// Whether the hook still arms the registration that queued it.
    pub current: bool,
}

/// Whose firings a trace read may return.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FiringScope {
    /// This session's only, as the model's `history` reads them.
    Session,
    /// Any session's, as the inspector's swarm view reads them.
    Any,
}

/// A read-model enum and the storage enum spelled the same, converted by exhaustive matches, so
/// a variant added on either side fails to compile until it is mapped.
pub(crate) trait Mirrored: Copy + 'static {
    type Row: Copy;
    #[cfg(test)]
    const VARIANTS: &'static [Self];

    fn to_row(self) -> Self::Row;
    fn from_row(row: Self::Row) -> Self;
}

macro_rules! mirrored {
    ($($model:ident = $row:ident { $($variant:ident),+ $(,)? })+) => {$(
        impl Mirrored for $model {
            type Row = $row;
            #[cfg(test)]
            const VARIANTS: &'static [Self] = &[$(Self::$variant),+];

            fn to_row(self) -> $row {
                match self {
                    $(Self::$variant => $row::$variant),+
                }
            }

            fn from_row(row: $row) -> Self {
                match row {
                    $($row::$variant => Self::$variant),+
                }
            }
        }
    )+};
}

mirrored! {
    ArmOrigin = HookOrigin { Manual, Sdk }
    TriggerKind = HookTrigger {
        Armed, Idle, NeedsInput, GoalFinished, MessageReceived, WorkFinished, Schedule,
        CommissionFinished,
    }
    FiringStatus = HookFiringStatus {
        Queued, Deferred, Running, Completed, Skipped, Released, Failed, RateLimited, Cancelled,
        Paused, Dropped, Interrupted,
    }
    StateOutcome = HookStateOutcome { Committed, Conflict }
    ActionKind = HookActionKind {
        Message, SetGoal, Notify, Done, Log,
    }
    ActionStatus = HookActionStatus {
        Running, Done, Failed, Refused, Queued, Delivered, Deduplicated, Dropped, Expired,
        Interrupted,
    }
    DeliveryMode = HookDelivery { Settled, Guide }
}

impl HookStore {
    pub fn spawn(state_dir: StateDir, session_id: SessionId) -> Result<Self, HookError> {
        let database = SessionDatabase::open(&state_dir).map_err(storage)?;
        let worker = Worker {
            database,
            session_id,
        };
        let (commands, queue) = flume::unbounded();
        let thread = thread::Builder::new()
            .name(THREAD_NAME.to_owned())
            .spawn(move || {
                for command in queue.iter() {
                    match command {
                        Command::Run(job) => job(&worker),
                        Command::Shutdown => break,
                    }
                }
            })
            .map_err(storage)?;
        Ok(Self {
            commands,
            thread: Arc::new(Mutex::new(Some(thread))),
        })
    }

    /// Arms, re-arms or disarms as `binding` says, keeping `spec` by its digest and how the
    /// arming was authorized. A binding that already exists keeps its state and marks.
    pub async fn bind(
        &self,
        binding: BindingView,
        spec: &HookSpec,
        authorization: &ArmAuthorization,
    ) -> Result<(), HookError> {
        let (digest, text) = (spec.digest(), spec.to_json().to_string());
        let authorization = serde_json::to_string(authorization).map_err(storage)?;
        self.call(move |worker| {
            let arming = HookArming {
                session_id: worker.session_id,
                hook: binding.name,
                digest: digest.clone(),
                origin: binding.origin.to_row(),
                armed: binding.armed,
                args: binding.args.to_string(),
                registration: binding.registration,
                authorization,
            };
            worker
                .database
                .insert_hook_source(worker.session_id, &digest, &text)
                .and_then(|_| worker.database.upsert_hook_binding(&arming))
                .map_err(|error| worker.owned_write_failed(worker.session_id, error))
        })
        .await
    }

    /// The spec stored under `digest`, which a binding arms.
    pub async fn load_spec(&self, digest: String) -> Result<Option<HookSpec>, HookError> {
        self.call(move |worker| {
            worker
                .database
                .load_hook_source(worker.session_id, &digest)
                .map_err(storage)?
                .map(|text| serde_json::from_str(&text).map_err(storage))
                .transpose()
        })
        .await
    }

    pub async fn load_binding(&self, name: String) -> Result<Option<BindingRecord>, HookError> {
        self.call(move |worker| {
            worker
                .database
                .load_hook_binding(worker.session_id, &name)
                .map_err(storage)?
                .map(binding_record)
                .transpose()
        })
        .await
    }

    /// Every binding of the session, by name.
    pub async fn load_bindings(&self) -> Result<Vec<BindingRecord>, HookError> {
        self.call(|worker| {
            worker
                .database
                .load_hook_bindings(worker.session_id)
                .map_err(storage)?
                .into_iter()
                .map(binding_record)
                .collect()
        })
        .await
    }

    pub async fn disarm(&self, name: String) -> Result<(), HookError> {
        self.call(move |worker| {
            worker
                .database
                .disarm_hook(worker.session_id, &name)
                .map_err(storage)
        })
        .await
    }

    pub async fn save_marks(&self, name: String, marks: BindingMarks) -> Result<(), HookError> {
        self.call(move |worker| {
            let marks = HookMarks {
                limiter: marks
                    .limiter
                    .map(|limiter| serde_json::to_string(&limiter))
                    .transpose()
                    .map_err(storage)?,
                schedule: marks.schedule.map(|schedule| schedule.to_string()),
                work_cursor: marks.work_cursor.map(|cursor| cursor.to_string()),
            };
            worker
                .database
                .save_hook_marks(worker.session_id, &name, &marks)
                .map_err(storage)
        })
        .await
    }

    /// Records an event waiting for its hook, with the `delivery` of the message it
    /// consumed, and prunes the hook's oldest finished firings.
    pub async fn insert_firing(
        &self,
        firing: NewHookFiring,
        delivery: Option<String>,
    ) -> Result<(), HookError> {
        self.call(move |worker| {
            match &delivery {
                Some(delivery) => worker
                    .database
                    .insert_consuming_hook_firing(&firing, delivery),
                None => worker.database.insert_hook_firing(&firing),
            }
            .map_err(|error| worker.owned_write_failed(firing.session_id, error))
        })
        .await
    }

    /// Gives up the message a pending firing consumed, which its session queued for the model
    /// again; `event` says so.
    pub async fn downgrade_firing(&self, fire_id: String, event: String) -> Result<(), HookError> {
        self.call(move |worker| {
            worker
                .database
                .downgrade_hook_firing(&fire_id, &event)
                .map_err(firing_error(&fire_id, None))
        })
        .await
    }

    /// Forgets the delivery a firing held, once its release succeeded or no release can read it.
    pub async fn clear_delivery(&self, fire_id: String) -> Result<(), HookError> {
        self.call(move |worker| {
            worker
                .database
                .clear_hook_delivery(&fire_id)
                .map_err(storage)
        })
        .await
    }

    /// Puts a firing back to wait until `until`, as a limit does to a one-shot event. Returns
    /// the attempts so far.
    pub async fn defer_firing(&self, fire_id: String, until: i64) -> Result<u64, HookError> {
        self.call(move |worker| {
            worker
                .database
                .defer_hook_firing(&fire_id, stored_millis(until))
                .map_err(firing_error(&fire_id, None))
        })
        .await
    }

    pub async fn start_firing(&self, fire_id: String) -> Result<(), HookError> {
        self.call(move |worker| {
            worker
                .database
                .start_hook_firing(&fire_id)
                .map_err(firing_error(&fire_id, None))
        })
        .await
    }

    /// Records a firing's final status, and commits its state in the same transaction.
    pub async fn finish_firing(
        &self,
        fire_id: String,
        end: HookFiringEnd,
    ) -> Result<FiringFinished, HookError> {
        self.call(move |worker| {
            worker
                .database
                .finish_hook_firing(&fire_id, &end)
                .map_err(firing_error(&fire_id, None))
        })
        .await
    }

    /// Journals an action as it starts, or as it is queued for delivery.
    pub async fn start_action(&self, action: NewHookAction) -> Result<(), HookError> {
        self.call(move |worker| {
            worker
                .database
                .start_hook_action(&action)
                .map_err(firing_error(&action.fire_id, None))
        })
        .await
    }

    pub async fn finish_action(
        &self,
        fire_id: String,
        seq: u64,
        end: HookActionEnd,
    ) -> Result<(), HookError> {
        self.call(move |worker| {
            worker
                .database
                .finish_hook_action(&fire_id, seq, &end)
                .map_err(firing_error(&fire_id, Some(seq)))
        })
        .await
    }

    /// Whether a delivery still waits to be saved as the message it becomes. Saving that message
    /// takes it out of the queue in the same transaction.
    pub async fn delivery_queued(&self, fire_id: String, seq: u64) -> Result<bool, HookError> {
        self.call(move |worker| {
            worker
                .database
                .hook_delivery_queued(&fire_id, seq)
                .map_err(storage)
        })
        .await
    }

    /// Writes how a settled busy period ended onto every delivery it made. Returns how many
    /// deliveries took it.
    pub async fn record_turn(
        &self,
        deliveries: Vec<(String, u64)>,
        outcome: TurnOutcome,
        cost: Option<f64>,
    ) -> Result<usize, HookError> {
        self.call(move |worker| {
            worker
                .database
                .record_hook_turn(&deliveries, outcome_text(outcome), cost)
                .map_err(storage)
        })
        .await
    }

    /// The deliveries waiting in the outbox, oldest first.
    pub async fn load_outbox(&self) -> Result<Vec<QueuedDelivery>, HookError> {
        self.call(|worker| {
            worker
                .database
                .load_hook_outbox(worker.session_id)
                .map_err(storage)?
                .into_iter()
                .map(|row| {
                    let request =
                        parse_json(row.pending.as_deref().unwrap_or(&row.action.request))?;
                    let request_cut = row.pending.is_none() && row.action.summary.request_cut;
                    let action = row.action.summary;
                    Ok(QueuedDelivery {
                        item: OutboxItem {
                            hook: row.hook,
                            fire_id: action.fire_id,
                            seq: action.seq,
                            kind: ActionKind::from_row(action.kind),
                            summary: request_summary(&request),
                            delivery: action
                                .delivery
                                .map(DeliveryMode::from_row)
                                .unwrap_or_default(),
                            queued_at: millis(action.started_ms),
                            expires_at: action.expires_ms.map(millis),
                            wait: None,
                        },
                        request,
                        request_cut,
                        finished: row.finished,
                        done_reason: row.done_reason,
                        current: row.current,
                    })
                })
                .collect()
        })
        .await
    }

    /// This session's newest firings, of one hook or of all.
    pub async fn load_firings(
        &self,
        name: Option<String>,
        limit: usize,
    ) -> Result<Vec<FiringSummary>, HookError> {
        self.call(move |worker| {
            let firings = worker
                .database
                .load_hook_firings(worker.session_id, name.as_deref(), limit)
                .map_err(storage)?;
            Ok(firings.into_iter().map(firing_summary).collect())
        })
        .await
    }

    /// One firing's trace, each action summarized from its request. Out of `scope`, a firing
    /// reads as missing.
    pub async fn load_firing(
        &self,
        fire_id: String,
        scope: FiringScope,
    ) -> Result<Option<FiringDetail>, HookError> {
        self.call(move |worker| {
            let Some(detail) = worker
                .database
                .load_hook_firing(&fire_id)
                .map_err(storage)?
                .filter(|detail| {
                    scope == FiringScope::Any
                        || detail.firing.summary.session_id == worker.session_id
                })
            else {
                return Ok(None);
            };
            let actions = detail
                .actions
                .into_iter()
                .map(|action| {
                    let request = worker
                        .database
                        .load_hook_action(&fire_id, action.seq)
                        .map_err(storage)?
                        .map(|row| parse_json(&row.request))
                        .transpose()?;
                    action_row(action, request.as_ref())
                })
                .collect::<Result<_, HookError>>()?;
            let firing = detail.firing;
            let error_source = match firing.summary.error.as_ref().and_then(|error| error.line) {
                Some(line) => worker
                    .database
                    .load_hook_source(firing.summary.session_id, &firing.summary.digest)
                    .map_err(storage)?
                    .and_then(|text| serde_json::from_str::<HookSpec>(&text).ok())
                    .and_then(|spec| source_line(spec.action.text(), line)),
                None => None,
            };
            Ok(Some(FiringDetail {
                event: parse_json(&firing.event)?,
                event_cut: firing.summary.event_cut,
                state_patch: firing.state_patch.as_deref().map(parse_json).transpose()?,
                patch_cut: firing.summary.patch_cut,
                firing: firing_summary(firing.summary),
                actions,
                error_source,
            }))
        })
        .await
    }

    /// One firing as listings show it, without loading its action bodies.
    pub async fn load_summary(&self, fire_id: String) -> Result<Option<FiringSummary>, HookError> {
        self.call(move |worker| {
            Ok(worker
                .database
                .load_hook_firing(&fire_id)
                .map_err(storage)?
                .map(|detail| firing_summary(detail.firing.summary)))
        })
        .await
    }

    /// The session's pending firings in the order they were queued. After [`Self::interrupt`]
    /// these are the waiting events a resumed session queues again.
    pub async fn load_pending(&self) -> Result<Vec<PendingFiring>, HookError> {
        self.call(|worker| {
            worker
                .database
                .load_pending_hook_firings(worker.session_id)
                .map_err(storage)?
                .into_iter()
                .map(|firing| {
                    Ok(PendingFiring {
                        event: parse_json(&firing.event)?,
                        event_cut: firing.summary.event_cut,
                        firing: firing_summary(firing.summary),
                    })
                })
                .collect()
        })
        .await
    }

    /// Whether the hook already has a firing for this message event, and whether that
    /// firing holds the message.
    pub async fn event_seen(
        &self,
        name: String,
        event_key: String,
    ) -> Result<HookEventSeen, HookError> {
        self.call(move |worker| {
            worker
                .database
                .hook_event_seen(worker.session_id, &name, &event_key)
                .map_err(storage)
        })
        .await
    }

    /// Applies the startup rules before the session arms anything: running firings become
    /// `interrupted`, and waiting events that resume fires again are dropped. Answers with the
    /// consumed messages finished firings still have to release.
    pub async fn interrupt(&self) -> Result<HookStartup, HookError> {
        self.call(|worker| {
            worker
                .database
                .interrupt_hook_firings(worker.session_id)
                .map_err(storage)
        })
        .await
    }

    /// One hook's binding, state and newest firings, in this session or in the one
    /// `session_id` names.
    pub async fn load_detail(
        &self,
        session_id: Option<SessionId>,
        name: String,
        limit: usize,
    ) -> Result<HookDetail, HookError> {
        self.call(move |worker| {
            let session_id = session_id.unwrap_or(worker.session_id);
            let binding = worker
                .database
                .load_hook_binding(session_id, &name)
                .map_err(storage)?;
            let firings = worker
                .database
                .load_hook_firings(session_id, Some(&name), limit)
                .map_err(storage)?;
            Ok(HookDetail {
                session_id: session_id.to_string(),
                state: binding.as_ref().map(state_view).transpose()?,
                binding: binding.map(binding_view).transpose()?,
                firings: firings.into_iter().map(firing_summary).collect(),
                name,
            })
        })
        .await
    }

    /// Lets queued commands finish, then stops the thread and waits for it.
    pub async fn shutdown(self) {
        let _ = self.commands.send(Command::Shutdown);
        let thread = self
            .thread
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(thread) = thread
            && let Err(error) = smol::unblock(move || thread.join()).await
        {
            warn!(?error, "hook store thread panicked");
        }
    }

    async fn call<T, F>(&self, job: F) -> Result<T, HookError>
    where
        T: Send + 'static,
        F: FnOnce(&Worker) -> Result<T, HookError> + Send + 'static,
    {
        let (reply, response) = flume::bounded(1);
        let job: Job = Box::new(move |worker| {
            let _ = reply.send(job(worker));
        });
        self.commands
            .send(Command::Run(job))
            .map_err(|_| HookError::Unavailable)?;
        response
            .recv_async()
            .await
            .map_err(|_| HookError::Unavailable)?
    }
}

impl Worker {
    /// A row that cascades from the session's record failed to insert, perhaps for want of that
    /// record.
    fn owned_write_failed(&self, session_id: SessionId, error: SessionError) -> HookError {
        match self.database.write_version(session_id) {
            Ok(None) => HookError::SessionNotSaved {
                session_id: session_id.to_string(),
            },
            _ => storage(error),
        }
    }
}

/// What `SessionMeta.hooks` keeps: the runtime's session counters, and the armed names
/// sorted.
pub fn stored_controls(controls: &SessionControls, mut armed: Vec<String>) -> StoredHookControls {
    armed.sort_unstable();
    armed.dedup();
    StoredHookControls {
        pause: controls.pause.as_ref().map(|latch| StoredPauseLatch {
            reason: latch.reason.clone(),
            source: match &latch.source {
                PauseSource::User => StoredPauseSource::User,
                PauseSource::Sdk => StoredPauseSource::Sdk,
            },
            at: latch.at,
        }),
        turn_window: StoredTurnWindow {
            turns: controls.turn_window.turns.clone(),
        },
        hook_turns: controls
            .hook_turns
            .iter()
            .map(|(name, window)| {
                let turns = window.turns.clone();
                (name.clone(), StoredTurnWindow { turns })
            })
            .collect(),
        unattended: StoredUnattendedTurns {
            count: controls.unattended.count,
        },
        delivery_backoff: StoredDeliveryBackoff {
            errors: controls.delivery_backoff.errors,
            until: controls.delivery_backoff.until,
        },
        armed,
    }
}

/// The runtime's session counters and the armed names a saved session kept.
pub fn session_controls(stored: StoredHookControls) -> (SessionControls, Vec<String>) {
    let controls = SessionControls {
        pause: stored.pause.map(|latch| PauseLatch {
            reason: latch.reason,
            source: match latch.source {
                StoredPauseSource::User => PauseSource::User,
                StoredPauseSource::Sdk => PauseSource::Sdk,
            },
            at: latch.at,
        }),
        turn_window: TurnWindow {
            turns: stored.turn_window.turns,
        },
        hook_turns: stored
            .hook_turns
            .into_iter()
            .map(|(name, window)| {
                (
                    name,
                    TurnWindow {
                        turns: window.turns,
                    },
                )
            })
            .collect(),
        unattended: UnattendedTurns {
            count: stored.unattended.count,
        },
        delivery_backoff: DeliveryBackoff {
            errors: stored.delivery_backoff.errors,
            until: stored.delivery_backoff.until,
        },
    };
    (controls, stored.armed)
}

fn binding_record(row: HookBindingRow) -> Result<BindingRecord, HookError> {
    Ok(BindingRecord {
        state: state_view(&row)?,
        limiter: acting_marks(&row.limiter)?,
        schedule: parse_json(&row.schedule)?,
        work_cursor: parse_json(&row.work_cursor)?,
        digest: row.digest.clone(),
        authorization: serde_json::from_str(&row.authorization).ok(),
        binding: binding_view(row)?,
    })
}

fn binding_view(row: HookBindingRow) -> Result<BindingView, HookError> {
    Ok(BindingView {
        args: parse_json(&row.args)?,
        name: row.hook,
        origin: ArmOrigin::from_row(row.origin),
        armed: row.armed,
        registration: row.registration,
    })
}

fn state_view(row: &HookBindingRow) -> Result<StateView, HookError> {
    Ok(StateView {
        value: parse_json(&row.state)?,
        revision: row.state_revision,
        written_at: row.state_written_ms.map(millis),
    })
}

/// A new binding stores `{}` until the runtime first saves its limiter marks.
fn acting_marks(text: &str) -> Result<ActingMarks, HookError> {
    match parse_json(text)? {
        Value::Object(fields) if fields.is_empty() => Ok(ActingMarks::default()),
        marks => serde_json::from_value(marks).map_err(storage),
    }
}

fn firing_summary(summary: HookFiringSummary) -> FiringSummary {
    FiringSummary {
        fire_id: summary.fire_id,
        hook: summary.hook,
        digest: summary.digest,
        trigger: TriggerKind::from_row(summary.trigger),
        trigger_index: summary.trigger_index,
        event_key: summary.event_key,
        consumed: summary.consumed,
        status: FiringStatus::from_row(summary.status),
        reason: summary.reason,
        error: summary.error.map(error_view),
        repeats: summary.repeats,
        attempts: summary.attempts,
        polls: summary.polls,
        state_outcome: summary.state_outcome.map(StateOutcome::from_row),
        queued_at: millis(summary.queued_ms),
        deferred_until: summary.deferred_until_ms.map(millis),
        started_at: summary.started_ms.map(millis),
        finished_at: summary.finished_ms.map(millis),
        action_count: summary.action_count,
        first_action: summary.first_action.map(ActionKind::from_row),
    }
}

fn action_row(action: HookActionSummary, request: Option<&Value>) -> Result<ActionRow, HookError> {
    Ok(ActionRow {
        seq: action.seq,
        kind: ActionKind::from_row(action.kind),
        line: action.line,
        column: action.column,
        status: ActionStatus::from_row(action.status),
        summary: request.map(request_summary).unwrap_or_default(),
        error: action.error,
        target: action.target,
        delivery: action.delivery.map(DeliveryMode::from_row),
        expires_at: action.expires_ms.map(millis),
        wait: None,
        turn_outcome: action.turn_outcome.map(parse_outcome).transpose()?,
        turn_cost: action.turn_cost,
        started_at: millis(action.started_ms),
        finished_at: action.finished_ms.map(millis),
        delivered_at: action.delivered_ms.map(millis),
        request_cut: action.request_cut,
        result_cut: action.result_cut,
    })
}

/// How a delivery's turn ended, spelled as the read model's serde spells it.
const fn outcome_text(outcome: TurnOutcome) -> &'static str {
    match outcome {
        TurnOutcome::Completed => "completed",
        TurnOutcome::Error => "error",
        TurnOutcome::Cancelled => "cancelled",
        TurnOutcome::MaxTurns => "max_turns",
    }
}

fn parse_outcome(text: String) -> Result<TurnOutcome, HookError> {
    serde_json::from_value(Value::String(text)).map_err(storage)
}

pub(super) fn error_view(error: FiringError) -> ErrorView {
    ErrorView {
        kind: error.kind,
        message: error.message,
        line: error.line,
        column: error.column,
    }
}

/// Line `line` of `source`, counted from 1.
pub(super) fn source_line(source: &str, line: u32) -> Option<String> {
    let index = usize::try_from(line).ok()?.checked_sub(1)?;
    source.lines().nth(index).map(str::to_owned)
}

fn parse_json(text: &str) -> Result<Value, HookError> {
    serde_json::from_str(text).map_err(storage)
}

/// Storage keeps unsigned milliseconds that it read from SQLite's signed integers.
fn millis(stored: u64) -> i64 {
    i64::try_from(stored).unwrap_or(i64::MAX)
}

/// A time before the epoch has already passed.
fn stored_millis(at: i64) -> u64 {
    u64::try_from(at).unwrap_or_default()
}

/// A refused firing or action write as the request contract names it. A missing action, unlike
/// a missing firing, keeps storage's message, which names the action.
fn firing_error(fire_id: &str, seq: Option<u64>) -> impl FnOnce(SessionError) -> HookError + '_ {
    move |error| match error {
        SessionError::Storage(StorageError::NotFound(_)) if seq.is_none() => {
            HookError::UnknownFiring {
                fire_id: fire_id.to_owned(),
            }
        }
        SessionError::Storage(StorageError::Io(ref refusal))
            if NOT_WAITING_REFUSALS.contains(&refusal.to_string().as_str()) =>
        {
            HookError::NotWaiting {
                fire_id: fire_id.to_owned(),
                seq,
            }
        }
        error => storage(error),
    }
}

fn storage(error: impl fmt::Display) -> HookError {
    HookError::Storage(error.to_string())
}

#[cfg(test)]
mod tests {
    use std::fmt::Debug;

    use serde::Serialize;
    use std::collections::BTreeMap;

    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use caudra_providers::{AutomationEventOrigin, Message};

    use super::*;
    use crate::StoredSession;
    use crate::hooks::testing::save_messages;

    const CWD: &str = "/project";
    const MODEL: &str = "test/model";
    const NAME: &str = "ci-watch";
    const OTHER_NAME: &str = "keep-going";
    const FIRE_ID: &str = "fire-1";
    const RUNNING_FIRE_ID: &str = "fire-running";
    const SUPERSEDED_FIRE_ID: &str = "fire-superseded";
    const MISSING_FIRE_ID: &str = "fire-missing";
    const SOURCE: &str = "export const meta = { triggers: [{ kind: \"idle\" }] };";
    const REQUEST_HASH: &str = "request-hash";
    const EVENT_KEY: &str = "delivery-1";
    const OTHER_EVENT_KEY: &str = "delivery-2";
    const MESSAGE_TEXT: &str = "look at CI";
    const PAUSE_REASON: &str = "Esc Esc";
    const SOURCE_LINE: u32 = 3;
    const FAILING_SOURCE: &str =
        "export const meta = {};\nconst count = 1;\nthrow new Error(`count ${count}`);\n";
    const FAILING_LINE: &str = "throw new Error(`count ${count}`);";
    const ERROR_KIND: &str = "script";
    const ERROR_MESSAGE: &str = "Division by zero";
    const ERROR_SHOWS_ITS_LINE: &str =
        "a failed firing's trace must quote the line its error points at";
    const SOURCE_COLUMN: u32 = 5;
    const POLLS: u64 = 2;
    const LIMIT: usize = 10;
    const TURN_COST: f64 = 0.25;
    const ACTED_AT: i64 = 1_700_000_000_000;
    const PAUSED_AT: i64 = 1_700_000_100_000;
    const BACKOFF_UNTIL: i64 = 1_700_000_200_000;
    const DEFER_UNTIL: i64 = 4_102_444_800_000;
    const UNATTENDED: u32 = 3;
    const BACKOFF_ERRORS: u32 = 2;
    const MAPPING_ROUND_TRIPS: &str = "every variant must map to storage and back to itself";
    const SPELLINGS_AGREE: &str = "the read model must spell a variant as storage's CHECK does";
    const MISSING_SESSION_IS_CLEAR: &str = "a write for an unsaved session must say so";
    const NEW_BINDING_IS_BLANK: &str = "a new binding must read with empty state and no marks";
    const MARKS_SURVIVE: &str = "saved marks must read back, and unsaved ones stay";
    const OUTBOX_SUMMARIZES: &str = "an outbox item must summarize the request it delivers";
    const DELIVERED_ONCE: &str = "an item must be delivered once";
    const TRACE_READS_BACK: &str = "a firing's trace must read back as the read model";
    const REFUSALS_ARE_TYPED: &str = "a firing past waiting must refuse with a request error";
    const RESTORE_KEEPS_ONE_SHOTS: &str =
        "restore must keep a waiting one-shot event with its payload";
    const RESTORE_INTERRUPTS: &str = "restore must interrupt a running firing";
    const ANY_SCOPE_READS_OTHERS: &str = "a trace of any session must read another's firing";
    const SESSION_SCOPE_STAYS_HOME: &str = "a trace of this session must not read another's firing";
    const CONTROLS_SURVIVE: &str = "the session controls must survive the session meta";
    const SHAPES_AGREE: &str = "a stored part must serialize like its runtime counterpart";
    const CLOSED_IS_UNAVAILABLE: &str = "a stopped store must refuse rather than hang";

    fn open() -> (TempDir, StateDir, SessionId) {
        let temp = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(temp.path().to_path_buf());
        let mut session = StoredSession::new(MODEL, CWD);
        session.save(&state_dir).unwrap();
        (temp, state_dir, session.id)
    }

    fn spec(source: &str) -> HookSpec {
        HookSpec::source(source)
    }

    fn args() -> Value {
        json!({"branch": "main"})
    }

    fn registration() -> String {
        spec(SOURCE).registration(&args())
    }

    fn binding() -> BindingView {
        BindingView {
            name: NAME.into(),
            origin: ArmOrigin::Manual,
            armed: true,
            args: args(),
            registration: registration(),
        }
    }

    fn authorization() -> ArmAuthorization {
        ArmAuthorization {
            registration: registration(),
            input: args(),
            silent: None,
        }
    }

    /// Saves the message a delivery became, which takes it out of the outbox.
    fn deliver(state_dir: &StateDir, session_id: SessionId, fire_id: &str, seq: u32) {
        let mut message = Message::user(MESSAGE_TEXT.into());
        message.automation_event = Some(AutomationEventOrigin {
            automation: NAME.into(),
            fire_id: fire_id.into(),
            seq,
        });
        save_messages(state_dir, session_id, &[message]);
    }

    fn event() -> Value {
        json!({"kind": "idle", "outcome": "completed"})
    }

    fn request() -> Value {
        json!({"kind": "message", "text": MESSAGE_TEXT})
    }

    fn firing(session_id: SessionId, fire_id: &str, trigger: TriggerKind) -> NewHookFiring {
        NewHookFiring {
            fire_id: fire_id.into(),
            session_id,
            hook: NAME.into(),
            digest: spec(SOURCE).digest(),
            trigger: trigger.to_row(),
            trigger_index: 0,
            event: event().to_string(),
            event_key: None,
            consumed: false,
            registration: registration(),
        }
    }

    fn action(fire_id: &str, kind: ActionKind, status: ActionStatus) -> NewHookAction {
        NewHookAction {
            fire_id: fire_id.into(),
            seq: 0,
            kind: kind.to_row(),
            line: Some(SOURCE_LINE),
            column: Some(SOURCE_COLUMN),
            request_hash: REQUEST_HASH.into(),
            request: request().to_string(),
            status: status.to_row(),
            delivery: (status == ActionStatus::Queued).then_some(DeliveryMode::Settled.to_row()),
            expires_ms: None,
        }
    }

    fn ending(status: FiringStatus) -> HookFiringEnd {
        HookFiringEnd {
            status: status.to_row(),
            reason: None,
            error: None,
            polls: POLLS,
            state_patch: None,
            commit: None,
            done_action: None,
        }
    }

    fn done() -> HookActionEnd {
        HookActionEnd {
            status: ActionStatus::Done.to_row(),
            result: Some(json!({"status": 200}).to_string()),
            error: None,
            target: None,
        }
    }

    fn mirrors<M>()
    where
        M: Mirrored + Serialize + PartialEq + Debug,
        M::Row: fmt::Display,
    {
        for &variant in M::VARIANTS {
            let row = variant.to_row();
            assert_eq!(M::from_row(row), variant, "{MAPPING_ROUND_TRIPS}");
            assert_eq!(
                serde_json::to_value(variant).unwrap(),
                json!(row.to_string()),
                "{SPELLINGS_AGREE}"
            );
        }
    }

    #[test_case(mirrors::<ArmOrigin>; "arm_origin")]
    #[test_case(mirrors::<TriggerKind>; "trigger_kind")]
    #[test_case(mirrors::<FiringStatus>; "firing_status")]
    #[test_case(mirrors::<StateOutcome>; "state_outcome")]
    #[test_case(mirrors::<ActionKind>; "action_kind")]
    #[test_case(mirrors::<ActionStatus>; "action_status")]
    #[test_case(mirrors::<DeliveryMode>; "delivery_mode")]
    fn every_variant_maps_both_ways(check: fn()) {
        check();
    }

    #[test_case(TurnOutcome::Completed; "completed")]
    #[test_case(TurnOutcome::Error; "error")]
    #[test_case(TurnOutcome::Cancelled; "cancelled")]
    #[test_case(TurnOutcome::MaxTurns; "max_turns")]
    fn turn_outcomes_keep_their_spelling(outcome: TurnOutcome) {
        let text = outcome_text(outcome);

        assert_eq!(
            serde_json::to_value(outcome).unwrap(),
            json!(text),
            "{SPELLINGS_AGREE}"
        );
        assert_eq!(
            parse_outcome(text.to_owned()),
            Ok(outcome),
            "{MAPPING_ROUND_TRIPS}"
        );
    }

    #[test_case(PauseSource::User; "user")]
    #[test_case(PauseSource::Sdk; "sdk")]
    fn session_controls_survive_the_session_meta(source: PauseSource) {
        let controls = SessionControls {
            pause: Some(PauseLatch {
                reason: PAUSE_REASON.into(),
                source,
                at: PAUSED_AT,
            }),
            turn_window: TurnWindow {
                turns: vec![ACTED_AT, PAUSED_AT],
            },
            hook_turns: BTreeMap::from([(
                NAME.to_owned(),
                TurnWindow {
                    turns: vec![ACTED_AT],
                },
            )]),
            unattended: UnattendedTurns { count: UNATTENDED },
            delivery_backoff: DeliveryBackoff {
                errors: BACKOFF_ERRORS,
                until: Some(BACKOFF_UNTIL),
            },
        };
        let armed = vec![
            OTHER_NAME.to_owned(),
            NAME.to_owned(),
            OTHER_NAME.to_owned(),
        ];

        let stored = stored_controls(&controls, armed);

        assert_eq!(stored.armed, [NAME, OTHER_NAME]);
        assert_eq!(
            serde_json::to_value(&stored.pause).unwrap(),
            serde_json::to_value(&controls.pause).unwrap(),
            "{SHAPES_AGREE}"
        );
        assert_eq!(
            serde_json::to_value(&stored.turn_window).unwrap(),
            serde_json::to_value(&controls.turn_window).unwrap(),
            "{SHAPES_AGREE}"
        );
        assert_eq!(
            serde_json::to_value(&stored.unattended).unwrap(),
            serde_json::to_value(&controls.unattended).unwrap(),
            "{SHAPES_AGREE}"
        );
        assert_eq!(
            serde_json::to_value(&stored.delivery_backoff).unwrap(),
            serde_json::to_value(&controls.delivery_backoff).unwrap(),
            "{SHAPES_AGREE}"
        );
        assert_eq!(
            session_controls(stored),
            (controls, vec![NAME.to_owned(), OTHER_NAME.to_owned()]),
            "{CONTROLS_SURVIVE}"
        );
    }

    #[test]
    fn writes_for_an_unsaved_session_say_so() {
        smol::block_on(async {
            let temp = TempDir::new().unwrap();
            let state_dir = StateDir::from_path(temp.path().to_path_buf());
            let session_id = SessionId::generate();
            let store = HookStore::spawn(state_dir, session_id).unwrap();
            let not_saved = HookError::SessionNotSaved {
                session_id: session_id.to_string(),
            };

            assert_eq!(
                store.bind(binding(), &spec(SOURCE), &authorization()).await,
                Err(not_saved.clone()),
                "{MISSING_SESSION_IS_CLEAR}"
            );
            assert_eq!(
                store
                    .insert_firing(firing(session_id, FIRE_ID, TriggerKind::Armed), None)
                    .await,
                Err(not_saved),
                "{MISSING_SESSION_IS_CLEAR}"
            );
            store.shutdown().await;
        });
    }

    #[test]
    fn bindings_read_back_as_the_read_model() {
        smol::block_on(async {
            let (_temp, state_dir, session_id) = open();
            let store = HookStore::spawn(state_dir, session_id).unwrap();
            let marks = ActingMarks {
                acting: vec![ACTED_AT],
                failure_streak: 1,
                backoff_until: Some(BACKOFF_UNTIL),
            };
            let schedule = json!({"last": ACTED_AT});

            store
                .bind(binding(), &spec(SOURCE), &authorization())
                .await
                .unwrap();
            let fresh = store.load_binding(NAME.into()).await.unwrap().unwrap();
            store
                .save_marks(
                    NAME.into(),
                    BindingMarks {
                        limiter: Some(marks.clone()),
                        schedule: Some(schedule.clone()),
                        ..BindingMarks::default()
                    },
                )
                .await
                .unwrap();
            store.disarm(NAME.into()).await.unwrap();
            let edited = store.load_binding(NAME.into()).await.unwrap().unwrap();

            assert_eq!(fresh.binding, binding());
            assert_eq!(
                (&fresh.state.value, fresh.state.revision, &fresh.limiter),
                (&json!({}), 0, &ActingMarks::default()),
                "{NEW_BINDING_IS_BLANK}"
            );
            assert_eq!(
                (&edited.limiter, &edited.schedule, &edited.work_cursor),
                (&marks, &schedule, &json!({})),
                "{MARKS_SURVIVE}"
            );
            assert_eq!(
                edited.binding,
                BindingView {
                    armed: false,
                    ..binding()
                }
            );
            assert_eq!(
                store.load_spec(spec(SOURCE).digest()).await.unwrap(),
                Some(spec(SOURCE))
            );

            store
                .bind(
                    BindingView {
                        origin: ArmOrigin::Sdk,
                        ..binding()
                    },
                    &spec(SOURCE),
                    &authorization(),
                )
                .await
                .unwrap();
            let records = store.load_bindings().await.unwrap();
            assert_eq!(records.len(), 1);
            assert_eq!(
                (records[0].binding.origin, records[0].binding.armed),
                (ArmOrigin::Sdk, true)
            );
            assert_eq!(records[0].state.value, json!({}));
            store.shutdown().await;
        });
    }

    #[test_case(1 => Some("first".to_owned()); "first")]
    #[test_case(3 => Some("third".to_owned()); "last")]
    #[test_case(0 => None; "zero")]
    #[test_case(4 => None; "past_the_end")]
    fn source_lines_count_from_one(line: u32) -> Option<String> {
        source_line("first\nsecond\nthird\n", line)
    }

    #[test]
    fn a_failed_firing_quotes_the_line_its_error_points_at() {
        smol::block_on(async {
            let (_temp, state_dir, session_id) = open();
            let store = HookStore::spawn(state_dir, session_id).unwrap();
            let failing = spec(FAILING_SOURCE);
            store
                .bind(binding(), &failing, &authorization())
                .await
                .unwrap();
            let firing = NewHookFiring {
                digest: failing.digest(),
                ..firing(session_id, FIRE_ID, TriggerKind::Idle)
            };
            store.insert_firing(firing, None).await.unwrap();
            store.start_firing(FIRE_ID.into()).await.unwrap();
            let failed = HookFiringEnd {
                error: Some(FiringError {
                    kind: ERROR_KIND.into(),
                    message: ERROR_MESSAGE.into(),
                    line: Some(SOURCE_LINE),
                    column: Some(SOURCE_COLUMN),
                }),
                ..ending(FiringStatus::Failed)
            };
            store.finish_firing(FIRE_ID.into(), failed).await.unwrap();

            let detail = store
                .load_firing(FIRE_ID.into(), FiringScope::Session)
                .await
                .unwrap()
                .unwrap();

            assert_eq!(
                detail.error_source.as_deref(),
                Some(FAILING_LINE),
                "{ERROR_SHOWS_ITS_LINE}"
            );
            store.shutdown().await;
        });
    }

    #[test]
    fn a_firing_trace_reads_back_as_the_read_model() {
        smol::block_on(async {
            let (_temp, state_dir, session_id) = open();
            let store = HookStore::spawn(state_dir.clone(), session_id).unwrap();
            store
                .bind(binding(), &spec(SOURCE), &authorization())
                .await
                .unwrap();
            let keyed = NewHookFiring {
                event_key: Some(EVENT_KEY.into()),
                ..firing(session_id, FIRE_ID, TriggerKind::Idle)
            };
            store.insert_firing(keyed, None).await.unwrap();
            store.start_firing(FIRE_ID.into()).await.unwrap();
            store
                .start_action(action(FIRE_ID, ActionKind::Message, ActionStatus::Queued))
                .await
                .unwrap();

            let outbox = store.load_outbox().await.unwrap();
            let queued = store.delivery_queued(FIRE_ID.into(), 0).await.unwrap();
            deliver(&state_dir, session_id, FIRE_ID, 0);
            let requeued = store.delivery_queued(FIRE_ID.into(), 0).await.unwrap();
            let recorded = store
                .record_turn(
                    vec![(FIRE_ID.into(), 0)],
                    TurnOutcome::Completed,
                    Some(TURN_COST),
                )
                .await;
            store
                .finish_firing(FIRE_ID.into(), ending(FiringStatus::Completed))
                .await
                .unwrap();
            let detail = store
                .load_firing(FIRE_ID.into(), FiringScope::Session)
                .await
                .unwrap()
                .unwrap();

            assert_eq!(outbox.len(), 1);
            assert_eq!(outbox[0].item.summary, MESSAGE_TEXT, "{OUTBOX_SUMMARIZES}");
            assert_eq!(
                (outbox[0].item.kind, outbox[0].item.delivery),
                (ActionKind::Message, DeliveryMode::Settled)
            );
            assert_eq!(
                (&outbox[0].request, outbox[0].request_cut),
                (&request(), false)
            );
            assert!(queued && !requeued, "{DELIVERED_ONCE}");
            assert_eq!(recorded, Ok(1));
            assert_eq!(
                (detail.firing.status, detail.firing.trigger),
                (FiringStatus::Completed, TriggerKind::Idle),
                "{TRACE_READS_BACK}"
            );
            assert_eq!(
                (detail.firing.polls, detail.firing.first_action),
                (POLLS, Some(ActionKind::Message))
            );
            assert_eq!((&detail.event, detail.event_cut), (&event(), false));
            let row = &detail.actions[0];
            assert_eq!(
                (row.status, row.summary.as_str()),
                (ActionStatus::Delivered, MESSAGE_TEXT),
                "{TRACE_READS_BACK}"
            );
            assert_eq!(
                (row.turn_outcome, row.turn_cost),
                (Some(TurnOutcome::Completed), Some(TURN_COST))
            );
            assert!(row.delivered_at.is_some());
            assert_eq!(
                store.load_firings(None, LIMIT).await.unwrap(),
                [detail.firing]
            );
            assert!(
                store
                    .load_firing(MISSING_FIRE_ID.into(), FiringScope::Any)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert_eq!(
                store.event_seen(NAME.into(), EVENT_KEY.into()).await,
                Ok(HookEventSeen::Handed)
            );
            assert_eq!(
                store.event_seen(NAME.into(), OTHER_EVENT_KEY.into()).await,
                Ok(HookEventSeen::Unseen)
            );
            store.shutdown().await;
        });
    }

    #[test]
    fn firings_past_waiting_refuse_with_request_errors() {
        smol::block_on(async {
            let (_temp, state_dir, session_id) = open();
            let store = HookStore::spawn(state_dir, session_id).unwrap();
            store
                .insert_firing(firing(session_id, FIRE_ID, TriggerKind::Armed), None)
                .await
                .unwrap();
            store.start_firing(FIRE_ID.into()).await.unwrap();
            store
                .start_action(action(FIRE_ID, ActionKind::Log, ActionStatus::Running))
                .await
                .unwrap();
            store
                .finish_action(FIRE_ID.into(), 0, done())
                .await
                .unwrap();
            store
                .finish_firing(FIRE_ID.into(), ending(FiringStatus::Completed))
                .await
                .unwrap();
            let firing_not_waiting = HookError::NotWaiting {
                fire_id: FIRE_ID.into(),
                seq: None,
            };

            assert_eq!(
                store.start_firing(FIRE_ID.into()).await,
                Err(firing_not_waiting.clone()),
                "{REFUSALS_ARE_TYPED}"
            );
            assert_eq!(
                store.defer_firing(FIRE_ID.into(), DEFER_UNTIL).await,
                Err(firing_not_waiting.clone()),
                "{REFUSALS_ARE_TYPED}"
            );
            assert_eq!(
                store
                    .finish_firing(FIRE_ID.into(), ending(FiringStatus::Dropped))
                    .await
                    .unwrap_err(),
                firing_not_waiting,
                "{REFUSALS_ARE_TYPED}"
            );
            assert_eq!(
                store.finish_action(FIRE_ID.into(), 0, done()).await,
                Err(HookError::NotWaiting {
                    fire_id: FIRE_ID.into(),
                    seq: Some(0),
                }),
                "{REFUSALS_ARE_TYPED}"
            );
            assert_eq!(
                store.start_firing(MISSING_FIRE_ID.into()).await,
                Err(HookError::UnknownFiring {
                    fire_id: MISSING_FIRE_ID.into(),
                }),
                "{REFUSALS_ARE_TYPED}"
            );
            store.shutdown().await;
        });
    }

    #[test]
    fn restore_interrupts_running_firings_and_keeps_waiting_one_shots() {
        smol::block_on(async {
            let (_temp, state_dir, session_id) = open();
            let store = HookStore::spawn(state_dir, session_id).unwrap();
            store
                .insert_firing(firing(session_id, RUNNING_FIRE_ID, TriggerKind::Idle), None)
                .await
                .unwrap();
            store.start_firing(RUNNING_FIRE_ID.into()).await.unwrap();
            store
                .insert_firing(
                    firing(session_id, SUPERSEDED_FIRE_ID, TriggerKind::Armed),
                    None,
                )
                .await
                .unwrap();
            store
                .insert_firing(firing(session_id, FIRE_ID, TriggerKind::GoalFinished), None)
                .await
                .unwrap();
            let attempts = store.defer_firing(FIRE_ID.into(), DEFER_UNTIL).await;

            let startup = store.interrupt().await.unwrap();
            let pending = store.load_pending().await.unwrap();
            let running = store
                .load_firing(RUNNING_FIRE_ID.into(), FiringScope::Session)
                .await
                .unwrap()
                .unwrap();

            assert_eq!(attempts, Ok(1));
            assert_eq!(
                startup,
                HookStartup {
                    interrupted: 1,
                    dropped: 1,
                    releases: Vec::new(),
                }
            );
            assert_eq!(
                running.firing.status,
                FiringStatus::Interrupted,
                "{RESTORE_INTERRUPTS}"
            );
            assert_eq!(pending.len(), 1, "{RESTORE_KEEPS_ONE_SHOTS}");
            let waiting = &pending[0];
            assert_eq!(
                (waiting.firing.fire_id.as_str(), waiting.firing.status),
                (FIRE_ID, FiringStatus::Deferred),
                "{RESTORE_KEEPS_ONE_SHOTS}"
            );
            assert_eq!(waiting.firing.deferred_until, Some(DEFER_UNTIL));
            assert_eq!(
                (&waiting.event, waiting.event_cut),
                (&event(), false),
                "{RESTORE_KEEPS_ONE_SHOTS}"
            );
            store.shutdown().await;
        });
    }

    #[test]
    fn detail_and_any_scope_traces_read_other_sessions() {
        smol::block_on(async {
            let (_temp, state_dir, session_id) = open();
            let mut other = StoredSession::new(MODEL, CWD);
            other.save(&state_dir).unwrap();
            let store = HookStore::spawn(state_dir.clone(), session_id).unwrap();
            let other_store = HookStore::spawn(state_dir, other.id).unwrap();
            other_store
                .bind(binding(), &spec(SOURCE), &authorization())
                .await
                .unwrap();
            other_store
                .insert_firing(firing(other.id, FIRE_ID, TriggerKind::Armed), None)
                .await
                .unwrap();
            let detail = store
                .load_detail(Some(other.id), NAME.into(), LIMIT)
                .await
                .unwrap();
            let own = store.load_detail(None, NAME.into(), LIMIT).await.unwrap();
            let any_trace = store
                .load_firing(FIRE_ID.into(), FiringScope::Any)
                .await
                .unwrap();
            let session_trace = store
                .load_firing(FIRE_ID.into(), FiringScope::Session)
                .await
                .unwrap();

            assert_eq!(
                any_trace.map(|trace| trace.firing.fire_id),
                Some(FIRE_ID.to_owned()),
                "{ANY_SCOPE_READS_OTHERS}"
            );
            assert!(session_trace.is_none(), "{SESSION_SCOPE_STAYS_HOME}");

            assert_eq!(detail.session_id, other.id.to_string());
            assert_eq!(detail.binding, Some(binding()));
            assert_eq!(detail.state.map(|state| state.revision), Some(0));
            assert_eq!(detail.firings.len(), 1);
            assert_eq!(
                (own.session_id, own.binding, own.state, own.firings.len()),
                (session_id.to_string(), None, None, 0)
            );
            store.shutdown().await;
            other_store.shutdown().await;
        });
    }

    #[test]
    fn shutdown_joins_and_later_calls_are_unavailable() {
        smol::block_on(async {
            let (_temp, state_dir, session_id) = open();
            let store = HookStore::spawn(state_dir, session_id).unwrap();
            let handle = store.clone();

            store.shutdown().await;

            assert!(
                handle.thread.lock().unwrap().is_none(),
                "{CLOSED_IS_UNAVAILABLE}"
            );
            assert_eq!(
                handle.load_bindings().await,
                Err(HookError::Unavailable),
                "{CLOSED_IS_UNAVAILABLE}"
            );
            handle.shutdown().await;
        });
    }
}
