//! [`WireTabReport`]: what a session's runtime tells the tab that shows it besides its events,
//! sequenced per attachment and never published to the session's event hub, so ACP never sees
//! it.
//!
//! In process the runtime hands these to the tab over channels of its own, and the tab reads
//! the stop latch directly. [`TabReports`] drains those channels for one attachment, numbers
//! each report, and keeps [`WireTabSections`]: what a snapshot taken at report `reports` holds,
//! and what a front end folds the later frames into with [`WireTabSections::apply`].

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use caudra_automation::event::StartedBy;
use caudra_providers::{AutomationEventOrigin, WorkflowEventOrigin};
use caudra_storage::id::ControllerId;
use caudra_storage::sessions::{PendingConversationRevert, UnrecordedCall};
use flume::Receiver;
use futures_lite::future;
use serde::{Deserialize, Serialize};
use strum::VariantNames;

use super::frame::NativeError;
use super::host::WireModelRoute;
use super::payload::{WireController, WireSelectedMode};
use super::project::Project;
use super::unproject::FromWire;
use crate::headless::{Adoption, Broadcast, InteractiveRun, RunStarts, TabRuntime};
use crate::restart::{RestoredInterruption, ResumeOffer};
use crate::session::SessionSnapshot;
use crate::session::changes::{ReconcileReport, RevertPending};
use crate::session::control::Controller;
use crate::session::scheduler::{DeliveryReport, Recovered, ScheduledRetry, StopLatch};
use crate::{AgentEvent, AgentMode};

/// A run the session started, as the tab that shows it hears of it. `running_for` is how long
/// it had run when the host reported it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireRunStarted {
    pub run_id: u64,
    pub running_for: Duration,
    pub automatic: bool,
    pub started_by: Option<StartedBy>,
    pub closes_interruption: bool,
    pub task_event_ids: Vec<String>,
    pub workflow_events: Vec<WorkflowEventOrigin>,
    pub automation_events: Vec<AutomationEventOrigin>,
    /// The mode the run executes in, which a joined tab's copy takes as the session's.
    #[serde(default)]
    pub mode: Option<WireSelectedMode>,
}

impl Project for InteractiveRun {
    type Wire = WireRunStarted;

    fn project(&self) -> WireRunStarted {
        let Self {
            run_id,
            started,
            automatic,
            started_by,
            closes_interruption,
            task_event_ids,
            workflow_events,
            automation_events,
            mode,
        } = self;
        WireRunStarted {
            run_id: *run_id,
            running_for: started.elapsed(),
            automatic: *automatic,
            started_by: started_by.clone(),
            closes_interruption: *closes_interruption,
            task_event_ids: task_event_ids.clone(),
            workflow_events: workflow_events.clone(),
            automation_events: automation_events.clone(),
            mode: Some(mode.project()),
        }
    }
}

/// The mode and model a settled session put in force between runs, which a joined tab's copy
/// takes as the session's.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireAdopted {
    pub mode: WireSelectedMode,
    pub model: WireModelRoute,
}

impl Project for Adoption {
    type Wire = WireAdopted;

    fn project(&self) -> WireAdopted {
        WireAdopted {
            mode: self.mode.project(),
            model: WireModelRoute {
                model: self.model.clone(),
                home: self.home.clone(),
            },
        }
    }
}

impl FromWire for Adoption {
    fn from_wire(wire: WireAdopted) -> Result<Self, NativeError> {
        let WireAdopted {
            mode,
            model: WireModelRoute { model, home },
        } = wire;
        Ok(Self {
            mode: AgentMode::from_wire(mode)?,
            model,
            home,
        })
    }
}

wire_struct!(WireScheduledRetry from ScheduledRetry {
    attempt: u32,
    delay: Duration,
    notice: bool,
});

wire_struct!(WireRecovered from Recovered {
    attempts: u32,
    noticed: bool,
});

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum WireDeliveryReport {
    Retrying {
        retry: WireScheduledRetry,
        error: String,
    },
    Recovered(WireRecovered),
    StopFailed(String),
}

impl Project for DeliveryReport {
    type Wire = WireDeliveryReport;

    fn project(&self) -> WireDeliveryReport {
        match self {
            Self::Retrying { retry, error } => WireDeliveryReport::Retrying {
                retry: retry.project(),
                error: error.clone(),
            },
            Self::Recovered(recovered) => WireDeliveryReport::Recovered(recovered.project()),
            Self::StopFailed(error) => WireDeliveryReport::StopFailed(error.clone()),
        }
    }
}

impl FromWire for DeliveryReport {
    fn from_wire(wire: WireDeliveryReport) -> Result<Self, NativeError> {
        Ok(match wire {
            WireDeliveryReport::Retrying { retry, error } => Self::Retrying {
                retry: FromWire::from_wire(retry)?,
                error,
            },
            WireDeliveryReport::Recovered(recovered) => {
                Self::Recovered(FromWire::from_wire(recovered)?)
            }
            WireDeliveryReport::StopFailed(error) => Self::StopFailed(FromWire::from_wire(error)?),
        })
    }
}

wire_struct!(WireReconcileReport from ReconcileReport {
    notices: Vec<String>,
    pending_revert: Option<PendingConversationRevert>,
    unrecorded: Vec<UnrecordedCall>,
});

/// Whether the session refuses its runs because its work failed to stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireStopLatch {
    pub failed: bool,
}

impl Project for StopLatch {
    type Wire = WireStopLatch;

    fn project(&self) -> WireStopLatch {
        WireStopLatch {
            failed: self.refusal().is_some(),
        }
    }
}

/// Where the resume a tab's `/continue` offers stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireResumeOffer {
    Open,
    Resumed,
    Superseded,
}

impl Project for ResumeOffer {
    type Wire = WireResumeOffer;

    fn project(&self) -> WireResumeOffer {
        match self {
            Self::Open => WireResumeOffer::Open,
            Self::Resumed => WireResumeOffer::Resumed,
            Self::Superseded => WireResumeOffer::Superseded,
        }
    }
}

impl FromWire for ResumeOffer {
    fn from_wire(wire: WireResumeOffer) -> Result<Self, NativeError> {
        Ok(match wire {
            WireResumeOffer::Open => Self::Open,
            WireResumeOffer::Resumed => Self::Resumed,
            WireResumeOffer::Superseded => Self::Superseded,
        })
    }
}

/// One report the runtime made to the tab that shows the session.
#[derive(Debug, Clone, Serialize, Deserialize, VariantNames)]
#[serde(tag = "report", content = "body", rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum WireTabReport {
    Delivery(WireDeliveryReport),
    /// A person prompted the session, `None` for its own front end.
    PersonPrompt {
        controller: Option<WireController>,
    },
    Reconcile(WireReconcileReport),
    StopLatch(WireStopLatch),
    RunStarted(WireRunStarted),
    ResumeOffer(WireResumeOffer),
    Adopted(WireAdopted),
    /// Whether the session stands in a revert that Unrevert undoes.
    RevertPending(bool),
}

/// A [`WireTabReport`] numbered within its attachment, from 1.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireTabReportFrame {
    pub sequence: u64,
    pub report: WireTabReport,
}

/// What the tab reports leave a front end holding once it took the report at `reports`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireTabSections {
    pub reports: u64,
    pub stop_latch: WireStopLatch,
    pub reconcile: Option<WireReconcileReport>,
    pub run_started: Option<WireRunStarted>,
    pub resume_offer: WireResumeOffer,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub revert_pending: bool,
}

impl WireTabSections {
    /// Folds in `frame`, unless these sections already hold it.
    pub fn apply(&mut self, frame: &WireTabReportFrame) {
        if frame.sequence <= self.reports {
            return;
        }
        self.reports = frame.sequence;
        match &frame.report {
            WireTabReport::StopLatch(latch) => self.stop_latch = *latch,
            WireTabReport::Reconcile(report) => self.reconcile = Some(report.clone()),
            WireTabReport::RunStarted(run) => self.run_started = Some(run.clone()),
            WireTabReport::ResumeOffer(offer) => self.resume_offer = *offer,
            WireTabReport::RevertPending(pending) => self.revert_pending = *pending,
            WireTabReport::Delivery(_)
            | WireTabReport::PersonPrompt { .. }
            | WireTabReport::Adopted(_) => {}
        }
    }
}

/// Where a session's runtime reports to the tab that shows it: on the host, the runtime's own,
/// which each link to the session also follows, and on a front end's copy, its tab's, which the
/// host's reports reach through [`Self::deliver`].
#[derive(Clone, Default)]
pub struct TabReportChannels {
    pub reconcile: Broadcast<ReconcileReport>,
    pub delivery: Broadcast<DeliveryReport>,
    pub person_prompts: Broadcast<Option<Controller>>,
    pub run_starts: RunStarts,
    pub adoptions: Broadcast<Adoption>,
    pub stop_latch: Arc<StopLatch>,
    pub revert_pending: Arc<RevertPending>,
    /// What the session's reopening found cut off, whose resume offer the tab follows.
    pub restored: RestoredInterruption,
}

impl TabReportChannels {
    pub fn restore_run(
        &self,
        snapshot: &SessionSnapshot,
        sections: &WireTabSections,
    ) -> Result<(), NativeError> {
        let Some(run) = sections.run_started.as_ref() else {
            return Ok(());
        };
        if run.run_id < snapshot.first_run_id
            || run.run_id < snapshot.run_id
            || snapshot.run_boundary.as_ref().is_some_and(|boundary| {
                boundary.envelope.run_id >= run.run_id
                    && matches!(
                        boundary.envelope.event,
                        AgentEvent::Done { .. } | AgentEvent::Error { .. }
                    )
            })
            || self
                .run_starts
                .latest()
                .is_some_and(|heard| heard.run_id >= run.run_id)
        {
            return Ok(());
        }
        self.deliver(WireTabReport::RunStarted(run.clone()))
    }

    /// The channels `tab` reads, beside the session's `stop_latch`, `revert_pending` and
    /// `restored`.
    pub fn of(
        tab: &TabRuntime,
        stop_latch: Arc<StopLatch>,
        revert_pending: Arc<RevertPending>,
        restored: RestoredInterruption,
    ) -> Self {
        Self {
            reconcile: tab.reconcile_reports.clone(),
            delivery: tab.delivery_reports.clone(),
            person_prompts: tab.person_prompts.clone(),
            run_starts: tab.run_starts.clone(),
            adoptions: tab.adoptions.clone(),
            stop_latch,
            revert_pending,
            restored,
        }
    }

    /// Hands the tab `report` as the host's runtime made it, as that runtime would in process.
    pub fn deliver(&self, report: WireTabReport) -> Result<(), NativeError> {
        match report {
            WireTabReport::Delivery(report) => {
                self.delivery.publish(&FromWire::from_wire(report)?);
            }
            WireTabReport::PersonPrompt { controller } => {
                self.person_prompts
                    .publish(&FromWire::from_wire(controller)?);
            }
            WireTabReport::Reconcile(report) => {
                self.reconcile.publish(&FromWire::from_wire(report)?);
            }
            WireTabReport::StopLatch(WireStopLatch { failed }) => self.stop_latch.latch(failed),
            WireTabReport::RunStarted(run) => self.run_starts.publish(&FromWire::from_wire(run)?),
            WireTabReport::ResumeOffer(offer) => self.restored.hear(FromWire::from_wire(offer)?),
            WireTabReport::RevertPending(pending) => self.revert_pending.set(pending),
            WireTabReport::Adopted(adopted) => {
                self.adoptions.publish(&FromWire::from_wire(adopted)?);
            }
        }
        Ok(())
    }
}

impl FromWire for InteractiveRun {
    fn from_wire(wire: WireRunStarted) -> Result<Self, NativeError> {
        let WireRunStarted {
            run_id,
            running_for,
            automatic,
            started_by,
            closes_interruption,
            task_event_ids,
            workflow_events,
            automation_events,
            mode,
        } = wire;
        let now = Instant::now();
        Ok(Self {
            run_id,
            started: now.checked_sub(running_for).unwrap_or(now),
            automatic,
            started_by,
            closes_interruption,
            task_event_ids,
            workflow_events,
            automation_events,
            mode: mode
                .map(AgentMode::from_wire)
                .transpose()?
                .unwrap_or_default(),
        })
    }
}

/// The sections one attachment's [`TabReports`] keep, as a snapshot of the attachment reads
/// them.
#[derive(Clone)]
pub struct TabSections(Arc<Mutex<WireTabSections>>);

impl TabSections {
    pub fn load(&self) -> WireTabSections {
        self.held().clone()
    }

    fn held(&self) -> MutexGuard<'_, WireTabSections> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What woke a [`TabReports`].
enum Heard {
    Reconcile(ReconcileReport),
    RunStarted(InteractiveRun),
    Adopted(Adoption),
    Delivery(DeliveryReport),
    PersonPrompt(Option<Controller>),
    Moved,
}

/// One attachment's tab reports: what the runtime reported since the attachment followed its
/// channels, numbered, and folded into the sections a snapshot of the attachment carries. The
/// sections start from the reconcile the runtime reported last, which an attachment after it
/// learns from them. A prompt the attachment's own controller queued reports as its front end's.
pub struct TabReports {
    reconcile: Receiver<ReconcileReport>,
    delivery: Receiver<DeliveryReport>,
    person_prompts: Receiver<Option<Controller>>,
    run_starts: Receiver<InteractiveRun>,
    adoptions: Receiver<Adoption>,
    stop_latch: Arc<StopLatch>,
    latch_moves: Receiver<()>,
    revert_pending: Arc<RevertPending>,
    pending_moves: Receiver<()>,
    restored: RestoredInterruption,
    offer_moves: Receiver<()>,
    attached: Option<ControllerId>,
    sections: TabSections,
}

impl TabReports {
    /// Follows `channels` for the attachment of the controller `attached` names.
    pub fn new(channels: &TabReportChannels, attached: Option<ControllerId>) -> Self {
        let (reconciled, reconcile) = channels.reconcile.follow();
        let (started, run_starts) = channels.run_starts.follow();
        let stop_latch = Arc::clone(&channels.stop_latch);
        let sections = WireTabSections {
            reports: 0,
            stop_latch: stop_latch.project(),
            reconcile: reconciled.map(|report| report.project()),
            run_started: started.map(|run| run.project()),
            resume_offer: channels.restored.resume_offer().project(),
            revert_pending: channels.revert_pending.get(),
        };
        Self {
            reconcile,
            delivery: channels.delivery.subscribe(),
            person_prompts: channels.person_prompts.subscribe(),
            run_starts,
            adoptions: channels.adoptions.subscribe(),
            latch_moves: stop_latch.watch(),
            stop_latch,
            pending_moves: channels.revert_pending.watch(),
            revert_pending: Arc::clone(&channels.revert_pending),
            offer_moves: channels.restored.watch(),
            restored: channels.restored.clone(),
            attached,
            sections: TabSections(Arc::new(Mutex::new(sections))),
        }
    }

    /// What a snapshot of the attachment carries, as of the last report taken.
    pub fn sections(&self) -> TabSections {
        self.sections.clone()
    }

    /// Every report the runtime made since the last taken, numbered in the order taken, and
    /// one for the stop latch when it moved.
    pub fn drain(&self) -> Vec<WireTabReportFrame> {
        self.frames(None)
    }

    /// [`Self::drain`] once the runtime reported or the stop latch moved, pending for good once
    /// the runtime can report nothing more. Dropped before it is ready, it takes no report.
    pub async fn next(&self) -> Vec<WireTabReportFrame> {
        loop {
            let frames = self.frames(Some(self.heard().await));
            if !frames.is_empty() {
                return frames;
            }
        }
    }

    async fn heard(&self) -> Heard {
        future::or(
            future::or(
                heard(&self.reconcile, Heard::Reconcile),
                heard(&self.run_starts, Heard::RunStarted),
            ),
            future::or(
                future::or(
                    heard(&self.delivery, Heard::Delivery),
                    heard(&self.person_prompts, Heard::PersonPrompt),
                ),
                future::or(
                    heard(&self.adoptions, Heard::Adopted),
                    future::or(
                        heard(&self.latch_moves, |()| Heard::Moved),
                        future::or(
                            heard(&self.offer_moves, |()| Heard::Moved),
                            heard(&self.pending_moves, |()| Heard::Moved),
                        ),
                    ),
                ),
            ),
        )
        .await
    }

    fn frames(&self, heard: Option<Heard>) -> Vec<WireTabReportFrame> {
        let (mut reconciled, mut started, mut delivered, mut prompted) = (None, None, None, None);
        let mut adopted = None;
        match heard {
            Some(Heard::Reconcile(report)) => reconciled = Some(report),
            Some(Heard::RunStarted(run)) => started = Some(run),
            Some(Heard::Adopted(adoption)) => adopted = Some(adoption),
            Some(Heard::Delivery(report)) => delivered = Some(report),
            Some(Heard::PersonPrompt(controller)) => prompted = Some(controller),
            Some(Heard::Moved) | None => {}
        }
        let mut sections = self.sections.held();
        let mut reports = Vec::new();
        for report in reconciled.into_iter().chain(self.reconcile.try_iter()) {
            let report = report.project();
            sections.reconcile = Some(report.clone());
            reports.push(WireTabReport::Reconcile(report));
        }
        for run in started.into_iter().chain(self.run_starts.try_iter()) {
            let run = run.project();
            sections.run_started = Some(run.clone());
            reports.push(WireTabReport::RunStarted(run));
        }
        reports.extend(
            adopted
                .into_iter()
                .chain(self.adoptions.try_iter())
                .map(|adoption| WireTabReport::Adopted(adoption.project())),
        );
        reports.extend(
            delivered
                .into_iter()
                .chain(self.delivery.try_iter())
                .map(|report| WireTabReport::Delivery(report.project())),
        );
        reports.extend(
            prompted
                .into_iter()
                .chain(self.person_prompts.try_iter())
                .map(|controller| WireTabReport::PersonPrompt {
                    controller: controller
                        .filter(|controller| Some(controller.id) != self.attached)
                        .project(),
                }),
        );
        self.latch_moves.drain();
        let latch = self.stop_latch.project();
        if latch != sections.stop_latch {
            sections.stop_latch = latch;
            reports.push(WireTabReport::StopLatch(latch));
        }
        self.offer_moves.drain();
        let offer = self.restored.resume_offer().project();
        if offer != sections.resume_offer {
            sections.resume_offer = offer;
            reports.push(WireTabReport::ResumeOffer(offer));
        }
        self.pending_moves.drain();
        let pending = self.revert_pending.get();
        if pending != sections.revert_pending {
            sections.revert_pending = pending;
            reports.push(WireTabReport::RevertPending(pending));
        }
        reports
            .into_iter()
            .map(|report| {
                sections.reports += 1;
                WireTabReportFrame {
                    sequence: sections.reports,
                    report,
                }
            })
            .collect()
    }
}

/// What `receiver` hands next, as `as_heard` names it, pending for good once nothing can send.
async fn heard<T>(receiver: &Receiver<T>, as_heard: impl FnOnce(T) -> Heard) -> Heard {
    match receiver.recv_async().await {
        Ok(value) => as_heard(value),
        Err(_) => future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::time::Instant;

    use caudra_storage::id::ControllerId;
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::*;
    use crate::session::scheduler::STOP_FAILED_REFUSAL;

    const AUTOMATION: &str = "nightly";
    const FIRE_ID: &str = "fire-1";
    const FIRST_RUN: u64 = 4;
    const LATER_RUN: u64 = 6;
    const NOTICE: &str = "reverted files were reconciled";
    const ERROR: &str = "disk full";
    const ASKER: &str = "phone";
    const ADOPTED_MODEL: &str = "anthropic/claude-opus";
    const HOME_MODEL: &str = "openai/gpt-5";
    const ATTEMPT: u32 = 2;
    const DELAY: Duration = Duration::from_secs(4);
    const FOLD_DIVERGED: &str =
        "sections folded with the reports after them must match the host's after them";
    const SECTION_UNCHANGED: &str = "the reports after the snapshot must change every section";
    const STARTER_LOST: &str = "a run start must say who started the run";
    const REPORT_UNSAMPLED: &str = "every tab report variant must have a round-trip sample";
    const DELIVERY_DIVERGED: &str = "a tab must hear each report as the host's runtime made it";
    const RECONCILE_UNLEARNED: &str = "an attachment must learn the reconcile reported before it";
    const OWN_PROMPT_NAMED: &str = "a prompt the attachment's own controller queued is its own";
    const CLEARED_LATCH_UNHEARD: &str = "a latch a later stop cleared must reach the attachment";

    fn attached() -> (TabReportChannels, TabReports) {
        let runtime = TabReportChannels::default();
        let reports = TabReports::new(&runtime, None);
        (runtime, reports)
    }

    fn run(run_id: u64) -> InteractiveRun {
        InteractiveRun {
            run_id,
            started: Instant::now(),
            automatic: true,
            started_by: Some(StartedBy::Automation {
                automation: AUTOMATION.to_owned(),
                fire_id: FIRE_ID.to_owned(),
            }),
            closes_interruption: false,
            task_event_ids: Vec::new(),
            workflow_events: Vec::new(),
            automation_events: Vec::new(),
            mode: AgentMode::ReadOnly,
        }
    }

    fn adoption() -> Adoption {
        Adoption {
            mode: AgentMode::ReadOnly,
            model: ADOPTED_MODEL.to_owned(),
            home: Some(HOME_MODEL.to_owned()),
        }
    }

    fn reconciled() -> ReconcileReport {
        ReconcileReport {
            notices: vec![NOTICE],
            pending_revert: None,
            unrecorded: Vec::new(),
        }
    }

    fn json<T: Serialize>(value: &T) -> Value {
        serde_json::to_value(value).expect("a tab report serializes")
    }

    /// The sections a front end took at a snapshot, those folded with every frame drained
    /// before and after it, and the host's truth once every report was drained.
    fn folded_and_held() -> (Value, Value, Value) {
        let (runtime, reports) = attached();
        runtime.run_starts.publish(&run(FIRST_RUN));
        runtime.stop_latch.settle_for_test(false);
        let mut frames = reports.drain();
        let at_snapshot = reports.sections().load();

        runtime.reconcile.publish(&reconciled());
        runtime.run_starts.publish(&run(LATER_RUN));
        runtime
            .delivery
            .publish(&DeliveryReport::StopFailed(ERROR.to_owned()));
        runtime.person_prompts.publish(&None);
        runtime.stop_latch.settle_for_test(true);
        runtime.restored.hear(ResumeOffer::Resumed);
        runtime.revert_pending.set(true);
        frames.extend(reports.drain());

        let mut folded = at_snapshot.clone();
        for frame in &frames {
            folded.apply(frame);
        }
        let held = json(&WireTabSections {
            reports: frames.len() as u64,
            stop_latch: runtime.stop_latch.project(),
            reconcile: Some(reconciled().project()),
            run_started: Some(run(LATER_RUN).project()),
            resume_offer: runtime.restored.resume_offer().project(),
            revert_pending: runtime.revert_pending.get(),
        });
        (json(&at_snapshot), json(&folded), held)
    }

    #[test_case("/reports" ; "reports")]
    #[test_case("/stop_latch" ; "stop_latch")]
    #[test_case("/reconcile" ; "reconcile")]
    #[test_case("/run_started/run_id" ; "run_started")]
    #[test_case("/resume_offer" ; "resume_offer")]
    #[test_case("/revert_pending" ; "revert_pending")]
    fn sections_folded_with_the_reports_after_them_match_the_host(section: &str) {
        let (at_snapshot, folded, held) = folded_and_held();
        assert_ne!(
            at_snapshot.pointer(section),
            held.pointer(section),
            "{SECTION_UNCHANGED}"
        );
        assert_eq!(
            folded.pointer(section),
            held.pointer(section),
            "{FOLD_DIVERGED}"
        );
    }

    #[test]
    fn a_run_start_carries_who_started_it() {
        let wire = json(&WireTabReport::RunStarted(run(FIRST_RUN).project()));
        assert_eq!(
            wire["body"]["started_by"],
            json!({ "kind": "automation", "automation": AUTOMATION, "fire_id": FIRE_ID }),
            "{STARTER_LOST}"
        );
    }

    #[test]
    fn a_failed_stop_latches_the_section() {
        let (runtime, reports) = attached();
        runtime.stop_latch.settle_for_test(false);
        let frames = reports.drain();
        assert_eq!(runtime.stop_latch.refusal(), Some(STOP_FAILED_REFUSAL));
        assert!(matches!(
            frames.as_slice(),
            [WireTabReportFrame {
                sequence: 1,
                report: WireTabReport::StopLatch(WireStopLatch { failed: true }),
            }]
        ));
    }

    fn controller(label: &str) -> Controller {
        Controller {
            id: ControllerId::generate(),
            label: label.to_owned(),
        }
    }

    #[test]
    fn a_later_attachment_learns_the_last_reconcile() {
        let runtime = TabReportChannels::default();
        runtime.reconcile.publish(&reconciled());

        let reports = TabReports::new(&runtime, None);

        assert_eq!(
            json(&reports.sections().load().reconcile),
            json(&Some(reconciled().project())),
            "{RECONCILE_UNLEARNED}"
        );
        assert!(reports.drain().is_empty(), "{RECONCILE_UNLEARNED}");
    }

    #[test]
    fn a_prompt_of_the_attachments_own_controller_reports_as_its_own() {
        let runtime = TabReportChannels::default();
        let own = controller(ASKER);
        let other = controller(AUTOMATION);
        let reports = TabReports::new(&runtime, Some(own.id));
        runtime.person_prompts.publish(&Some(own));
        runtime.person_prompts.publish(&Some(other.clone()));

        let named: Vec<Value> = reports
            .drain()
            .iter()
            .map(|frame| json(&frame.report))
            .collect();

        assert_eq!(
            named,
            [
                json(&WireTabReport::PersonPrompt { controller: None }),
                json(&WireTabReport::PersonPrompt {
                    controller: Some(other).project()
                }),
            ],
            "{OWN_PROMPT_NAMED}"
        );
    }

    #[test]
    fn a_cleared_latch_wakes_the_attachment() {
        let (runtime, reports) = attached();
        runtime.stop_latch.settle_for_test(false);
        reports.drain();
        runtime.stop_latch.settle_for_test(true);

        let frames = smol::block_on(reports.next());

        assert!(
            matches!(
                frames.as_slice(),
                [WireTabReportFrame {
                    sequence: 2,
                    report: WireTabReport::StopLatch(WireStopLatch { failed: false }),
                }]
            ),
            "{CLEARED_LATCH_UNHEARD}"
        );
    }

    /// Every report a host's attachment takes, delivered to a front end's tab, reaches the tab
    /// as the host's runtime made it.
    #[test]
    fn every_report_delivered_reaches_the_tab_as_the_host_made_it() {
        let (host, at_host) = attached();
        let tab = TabReportChannels::default();
        let at_tab = TabReports::new(&tab, None);
        host.reconcile.publish(&reconciled());
        host.run_starts.publish(&run(FIRST_RUN));
        host.adoptions.publish(&adoption());
        host.delivery
            .publish(&DeliveryReport::StopFailed(ERROR.to_owned()));
        host.person_prompts.publish(&Some(controller(ASKER)));
        host.stop_latch.settle_for_test(false);
        host.restored.hear(ResumeOffer::Resumed);
        host.revert_pending.set(true);

        let sent = at_host.drain();
        for frame in &sent {
            tab.deliver(frame.report.clone()).unwrap();
        }
        let heard = at_tab.drain();

        let reports = |frames: &[WireTabReportFrame]| -> Vec<Value> {
            frames
                .iter()
                .map(|frame| {
                    let mut report = json(&frame.report);
                    if let Some(running_for) = report.pointer_mut("/body/running_for") {
                        *running_for = Value::Null;
                    }
                    report
                })
                .collect()
        };
        assert_eq!(sent.len(), WireTabReport::VARIANTS.len());
        assert_eq!(reports(&heard), reports(&sent), "{DELIVERY_DIVERGED}");
    }

    fn every_report() -> Vec<WireTabReport> {
        vec![
            WireTabReport::Delivery(
                DeliveryReport::Retrying {
                    retry: ScheduledRetry {
                        attempt: ATTEMPT,
                        delay: DELAY,
                        notice: true,
                    },
                    error: ERROR.to_owned(),
                }
                .project(),
            ),
            WireTabReport::Delivery(
                DeliveryReport::Recovered(Recovered {
                    attempts: ATTEMPT,
                    noticed: true,
                })
                .project(),
            ),
            WireTabReport::Delivery(DeliveryReport::StopFailed(ERROR.to_owned()).project()),
            WireTabReport::PersonPrompt {
                controller: Some(Controller {
                    id: ControllerId::generate(),
                    label: ASKER.to_owned(),
                })
                .project(),
            },
            WireTabReport::Reconcile(reconciled().project()),
            WireTabReport::StopLatch(WireStopLatch { failed: true }),
            WireTabReport::RunStarted(run(FIRST_RUN).project()),
            WireTabReport::ResumeOffer(WireResumeOffer::Superseded),
            WireTabReport::Adopted(adoption().project()),
            WireTabReport::RevertPending(true),
        ]
    }

    #[test]
    fn every_tab_report_round_trips() {
        let mut tags = BTreeSet::new();
        for report in every_report() {
            let frame = WireTabReportFrame {
                sequence: 1,
                report,
            };
            let sent = json(&frame);
            let decoded: WireTabReportFrame =
                serde_json::from_value(sent.clone()).expect("a tab report decodes");
            assert_eq!(json(&decoded), sent);
            tags.insert(
                sent["report"]["report"]
                    .as_str()
                    .expect("every tab report is tagged")
                    .to_owned(),
            );
        }
        let known: BTreeSet<String> = WireTabReport::VARIANTS
            .iter()
            .map(|variant| (*variant).to_owned())
            .collect();
        assert_eq!(tags, known, "{REPORT_UNSAMPLED}");
    }
}
