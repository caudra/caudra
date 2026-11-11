//! [`WireTabReport`]: what a session's runtime tells the tab that shows it besides its events,
//! sequenced per attachment and never published to the session's event hub, so ACP never sees
//! it.
//!
//! In process the runtime hands these to the tab over channels of its own, and the tab reads
//! the stop latch directly. [`TabReports`] drains those channels for one attachment, numbers
//! each report, and keeps [`WireTabSections`]: what a snapshot taken at report `reports` holds,
//! and what a front end folds the later frames into with [`WireTabSections::apply`].

use std::sync::Arc;
use std::time::Duration;

use caudra_automation::event::StartedBy;
use caudra_providers::{AutomationEventOrigin, WorkflowEventOrigin};
use caudra_storage::sessions::{PendingConversationRevert, UnrecordedCall};
use flume::Receiver;
use serde::{Deserialize, Serialize};
use strum::VariantNames;

use super::frame::NativeError;
use super::payload::WireController;
use super::project::Project;
use super::unproject::FromWire;
use crate::headless::InteractiveRun;
use crate::session::changes::ReconcileReport;
use crate::session::control::Controller;
use crate::session::scheduler::{DeliveryReport, Recovered, ScheduledRetry, StopLatch};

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
        }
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
            WireTabReport::Delivery(_) | WireTabReport::PersonPrompt { .. } => {}
        }
    }
}

/// The channels a session's runtime reports to the tab over, and the stop latch the tab reads.
pub struct TabReportSources {
    pub reconcile: Receiver<ReconcileReport>,
    pub delivery: Receiver<DeliveryReport>,
    pub person_prompts: Receiver<Option<Controller>>,
    pub run_starts: Receiver<InteractiveRun>,
    pub stop_latch: Arc<StopLatch>,
}

/// One attachment's tab reports: drained from the runtime's channels, numbered, and folded
/// into the sections a snapshot of the attachment carries.
pub struct TabReports {
    sources: TabReportSources,
    sections: WireTabSections,
}

impl TabReports {
    pub fn new(sources: TabReportSources) -> Self {
        let sections = WireTabSections {
            reports: 0,
            stop_latch: sources.stop_latch.project(),
            reconcile: None,
            run_started: None,
        };
        Self { sources, sections }
    }

    /// What a snapshot of the attachment carries, as of the last report drained.
    pub fn sections(&self) -> &WireTabSections {
        &self.sections
    }

    /// Every report the runtime made since the last call, numbered in the order taken, and
    /// one for the stop latch when it moved.
    pub fn drain(&mut self) -> Vec<WireTabReportFrame> {
        let TabReportSources {
            reconcile,
            delivery,
            person_prompts,
            run_starts,
            stop_latch,
        } = &self.sources;
        let sections = &mut self.sections;
        let mut reports = Vec::new();
        for report in reconcile.try_iter() {
            let report = report.project();
            sections.reconcile = Some(report.clone());
            reports.push(WireTabReport::Reconcile(report));
        }
        for run in run_starts.try_iter() {
            let run = run.project();
            sections.run_started = Some(run.clone());
            reports.push(WireTabReport::RunStarted(run));
        }
        reports.extend(
            delivery
                .try_iter()
                .map(|report| WireTabReport::Delivery(report.project())),
        );
        reports.extend(
            person_prompts
                .try_iter()
                .map(|controller| WireTabReport::PersonPrompt {
                    controller: controller.project(),
                }),
        );
        let latch = stop_latch.project();
        if latch != sections.stop_latch {
            sections.stop_latch = latch;
            reports.push(WireTabReport::StopLatch(latch));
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::time::Instant;

    use caudra_storage::id::CaudraId;
    use flume::Sender;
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
    const ATTEMPT: u32 = 2;
    const DELAY: Duration = Duration::from_secs(4);
    const FOLD_DIVERGED: &str =
        "sections folded with the reports after them must match the host's after them";
    const SECTION_UNCHANGED: &str = "the reports after the snapshot must change every section";
    const STARTER_LOST: &str = "a run start must say who started the run";
    const REPORT_UNSAMPLED: &str = "every tab report variant must have a round-trip sample";

    struct Runtime {
        reconcile: Sender<ReconcileReport>,
        delivery: Sender<DeliveryReport>,
        person_prompts: Sender<Option<Controller>>,
        run_starts: Sender<InteractiveRun>,
        stop_latch: Arc<StopLatch>,
    }

    fn attached() -> (Runtime, TabReports) {
        let (reconcile, reconcile_reports) = flume::bounded(1);
        let (delivery, delivery_reports) = flume::unbounded();
        let (person_prompts, prompted) = flume::unbounded();
        let (run_starts, runs) = flume::unbounded();
        let stop_latch = Arc::new(StopLatch::default());
        let reports = TabReports::new(TabReportSources {
            reconcile: reconcile_reports,
            delivery: delivery_reports,
            person_prompts: prompted,
            run_starts: runs,
            stop_latch: Arc::clone(&stop_latch),
        });
        let runtime = Runtime {
            reconcile,
            delivery,
            person_prompts,
            run_starts,
            stop_latch,
        };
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
        let (runtime, mut reports) = attached();
        runtime.run_starts.send(run(FIRST_RUN)).expect("open");
        runtime.stop_latch.settle_for_test(false);
        let mut frames = reports.drain();
        let at_snapshot = reports.sections().clone();

        runtime.reconcile.send(reconciled()).expect("open");
        runtime.run_starts.send(run(LATER_RUN)).expect("open");
        runtime
            .delivery
            .send(DeliveryReport::StopFailed(ERROR.to_owned()))
            .expect("open");
        runtime.person_prompts.send(None).expect("open");
        runtime.stop_latch.settle_for_test(true);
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
        });
        (json(&at_snapshot), json(&folded), held)
    }

    #[test_case("/reports" ; "reports")]
    #[test_case("/stop_latch" ; "stop_latch")]
    #[test_case("/reconcile" ; "reconcile")]
    #[test_case("/run_started/run_id" ; "run_started")]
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
        let (runtime, mut reports) = attached();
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
                    id: CaudraId::generate(),
                    label: ASKER.to_owned(),
                })
                .project(),
            },
            WireTabReport::Reconcile(reconciled().project()),
            WireTabReport::StopLatch(WireStopLatch { failed: true }),
            WireTabReport::RunStarted(run(FIRST_RUN).project()),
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
