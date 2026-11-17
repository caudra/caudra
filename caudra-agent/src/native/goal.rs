//! The host's goal and autopilot as a front end shows them: two sections of the snapshot, and
//! the frame a link sends each time either changed since it last sent them. Their clocks run on
//! from what was sent, so a clock running on alone is no change.

use caudra_config::AutopilotConfig;
use caudra_storage::autopilot::StoredAutopilot;
use caudra_storage::sessions::{StoredActiveGoal, StoredGoalResult};
use flume::Receiver;
use futures_lite::future;
use serde::{Deserialize, Serialize};

use super::frame::NativeError;
use super::payload::WireAutopilotDecision;
use super::project::Project;
use super::unproject::FromWire;
use crate::GoalHandle;
use crate::agent::{GoalPhase, StoredGoal};
use crate::autopilot::{AutopilotDecision, AutopilotHandle};

/// The goal the host's session holds: the active one, else the last one finished.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireGoalState {
    #[serde(default)]
    pub phase: GoalPhase,
    pub active: Option<StoredActiveGoal>,
    pub result: Option<StoredGoalResult>,
    pub continuation_limit: u32,
}

/// The host's `[autopilot]` limits, which its engagements run under.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireAutopilotLimits {
    pub max_continuations: Option<u32>,
    pub max_cost: Option<f64>,
    pub max_minutes: Option<u32>,
    pub error_retries: u32,
}

/// The autopilot the host's session holds: its engagement, `None` before the first, the
/// engagement's newest decisions, oldest first, and the limits it runs under.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireAutopilotState {
    pub engagement: Option<StoredAutopilot>,
    pub recent: Vec<WireAutopilotDecision>,
    pub limits: WireAutopilotLimits,
}

/// What a link's goal frame carries: both sections as the host holds them now. `autopilot` is
/// `None` while the host's session holds no autopilot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireGoalSections {
    pub goal: WireGoalState,
    pub autopilot: Option<WireAutopilotState>,
}

/// The handles a host reads both sections from.
#[derive(Clone, Copy)]
pub struct GoalReads<'a> {
    pub goal: &'a GoalHandle,
    pub autopilot: Option<&'a AutopilotHandle>,
}

impl GoalReads<'_> {
    pub fn changes(&self) -> GoalChanges {
        GoalChanges {
            goal: self.goal.watch(),
            autopilot: self.autopilot.map(AutopilotHandle::watch),
        }
    }

    pub fn sections(&self) -> WireGoalSections {
        Sample::of(*self).project()
    }
}

#[derive(Clone)]
pub struct GoalChanges {
    goal: Receiver<()>,
    autopilot: Option<Receiver<()>>,
}

impl GoalChanges {
    pub async fn next(&self) {
        future::or(
            async {
                let _ = self.goal.recv_async().await;
            },
            async {
                if let Some(changes) = &self.autopilot {
                    let _ = changes.recv_async().await;
                } else {
                    future::pending::<()>().await;
                }
            },
        )
        .await;
    }
}

/// Both sections as a link last sent them, so it sends them again only once they changed.
#[derive(Default)]
pub struct GoalWatch(Option<Sample>);

impl GoalWatch {
    /// Both sections, when they changed since the last call.
    pub fn changed(&mut self, reads: GoalReads<'_>) -> Option<WireGoalSections> {
        let sample = Sample::of(reads);
        let unclocked = sample.clone().unclocked();
        if self.0.as_ref() == Some(&unclocked) {
            return None;
        }
        self.0 = Some(unclocked);
        Some(sample.project())
    }
}

/// Both sections as the host's handles hold them.
#[derive(Clone, PartialEq)]
struct Sample {
    phase: GoalPhase,
    goal: StoredGoal,
    autopilot: Option<AutopilotSample>,
}

#[derive(Clone, PartialEq)]
struct AutopilotSample {
    engagement: Option<StoredAutopilot>,
    recent: Vec<AutopilotDecision>,
    limits: AutopilotConfig,
}

impl Sample {
    fn of(reads: GoalReads<'_>) -> Self {
        Self {
            phase: reads.goal.view().map(|goal| goal.phase).unwrap_or_default(),
            goal: reads.goal.stored(),
            autopilot: reads.autopilot.map(|autopilot| AutopilotSample {
                engagement: autopilot.stored(),
                recent: autopilot.recent_decisions(),
                limits: autopilot.limits(),
            }),
        }
    }

    /// The sample with the times its clocks ran left out.
    fn unclocked(mut self) -> Self {
        if let Some(active) = self.goal.active.as_mut() {
            active.elapsed_ms = 0;
        }
        if let Some(engagement) = self
            .autopilot
            .as_mut()
            .and_then(|autopilot| autopilot.engagement.as_mut())
        {
            engagement.elapsed_ms = 0;
        }
        self
    }

    fn project(self) -> WireGoalSections {
        let StoredGoal {
            active,
            result,
            continuation_limit,
            ..
        } = self.goal;
        WireGoalSections {
            goal: WireGoalState {
                phase: self.phase,
                active: active.map(|active| *active),
                result: result.map(|result| *result),
                continuation_limit: continuation_limit.unwrap_or_default(),
            },
            autopilot: self.autopilot.map(|autopilot| WireAutopilotState {
                engagement: autopilot.engagement,
                recent: autopilot.recent.iter().map(Project::project).collect(),
                limits: autopilot.limits.project(),
            }),
        }
    }
}

impl Project for AutopilotConfig {
    type Wire = WireAutopilotLimits;

    fn project(&self) -> WireAutopilotLimits {
        let Self {
            max_continuations,
            max_cost,
            max_minutes,
            error_retries,
        } = self.clone();
        WireAutopilotLimits {
            max_continuations,
            max_cost,
            max_minutes,
            error_retries,
        }
    }
}

impl From<WireAutopilotLimits> for AutopilotConfig {
    fn from(limits: WireAutopilotLimits) -> Self {
        let WireAutopilotLimits {
            max_continuations,
            max_cost,
            max_minutes,
            error_retries,
        } = limits;
        Self {
            max_continuations,
            max_cost,
            max_minutes,
            error_retries,
        }
    }
}

impl WireGoalSections {
    /// Shows both sections in a copy's handles, which take them as the host holds them and never
    /// run either.
    pub fn mirror(self, goal: &GoalHandle, autopilot: &AutopilotHandle) -> Result<(), NativeError> {
        let Self {
            goal: state,
            autopilot: held,
        } = self;
        goal.mirror(
            state.active.as_ref(),
            state.result.as_ref(),
            state.continuation_limit,
            state.phase,
        );
        let Some(held) = held else {
            autopilot.mirror(None, Vec::new(), AutopilotConfig::default());
            return Ok(());
        };
        let recent = held
            .recent
            .into_iter()
            .map(AutopilotDecision::from_wire)
            .collect::<Result<_, _>>()?;
        autopilot.mirror(held.engagement.as_ref(), recent, held.limits.into());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use serde_json::Value;
    use test_case::test_case;

    use super::*;
    use crate::GoalResult;
    use crate::automation::clock::FakeClock;
    use crate::autopilot::{ActionName, DecisionKind};

    const START_MS: i64 = 1_790_000_000_000;
    const CONDITION: &str = "the parser handles every fixture";
    const SUBJECT: &str = "shell: cargo test";
    const REASON: &str = "the user asked for the tests";
    const CONTINUATION_LIMIT: u32 = 12;
    const RAN: Duration = Duration::from_secs(90);
    const SHOWN_AS_HELD: &str = "a copy must show both sections as its host holds them";
    const CLOCK_ALONE: &str = "a clock running on alone is no change to send";
    const DECISION_SENT: &str = "a new decision must be sent";
    const NOTHING_LOGGED: &str = "a copy must journal nothing of the goal it shows";
    const RESULT_JSON: &str = r#"{"goal": 1, "set_at_ms": 1790000000000, "condition": "the parser handles every fixture", "verdict": "met", "reason": "every fixture passes", "evaluations": 2, "duration_ms": 90000, "usage": {"input": 10, "output": 5, "cache_creation": 1, "cache_read": 2}}"#;

    struct Handles {
        clock: Arc<FakeClock>,
        goal: GoalHandle,
        autopilot: AutopilotHandle,
    }

    impl Handles {
        fn new() -> Self {
            let clock = FakeClock::new(START_MS);
            Self {
                goal: GoalHandle::new(clock.clone()),
                autopilot: AutopilotHandle::new(clock.clone()),
                clock,
            }
        }

        fn reads(&self) -> GoalReads<'_> {
            GoalReads {
                goal: &self.goal,
                autopilot: Some(&self.autopilot),
            }
        }

        fn unclocked(&self) -> Value {
            serde_json::to_value(Sample::of(self.reads()).unclocked().project()).unwrap()
        }
    }

    fn limits() -> AutopilotConfig {
        AutopilotConfig {
            max_continuations: Some(3),
            max_cost: Some(2.5),
            max_minutes: Some(30),
            error_retries: 4,
        }
    }

    fn decision(seq: u32) -> AutopilotDecision {
        AutopilotDecision {
            seq,
            at_ms: u64::try_from(START_MS).unwrap(),
            kind: DecisionKind::Permission,
            action: ActionName::Allow,
            subject: SUBJECT.into(),
            reason: REASON.into(),
            agent: None,
            tool_use_id: None,
            history_len: 0,
            model: None,
            usage: None,
            cost: None,
            engagement: Some(1),
            item: None,
            payload: None,
            outcome: None,
        }
    }

    fn engaged_host() -> Handles {
        let host = Handles::new();
        host.goal.set_continuation_limit(CONTINUATION_LIMIT);
        host.goal.set(CONDITION).unwrap();
        host.autopilot.set_limits(limits());
        host.autopilot.engage(true, Some(CONDITION.to_owned()));
        host.autopilot.record(decision(1));
        host.goal.take_log();
        host
    }

    fn finished_host() -> Handles {
        let host = Handles::new();
        host.goal.set_continuation_limit(CONTINUATION_LIMIT);
        let result: StoredGoalResult = serde_json::from_str(RESULT_JSON).unwrap();
        host.goal.restore_finished(GoalResult::from(&result));
        host
    }

    fn sent(sections: &WireGoalSections) -> WireGoalSections {
        serde_json::from_slice(&serde_json::to_vec(sections).unwrap()).unwrap()
    }

    #[test_case(engaged_host ; "pursuing")]
    #[test_case(finished_host ; "finished")]
    fn a_copy_shows_both_sections_as_its_host_holds_them(host: fn() -> Handles) {
        let host = host();
        let copy = Handles::new();
        sent(&host.reads().sections())
            .mirror(&copy.goal, &copy.autopilot)
            .unwrap();
        assert_eq!(copy.unclocked(), host.unclocked(), "{SHOWN_AS_HELD}");
        assert!(!copy.goal.has_unlogged(), "{NOTHING_LOGGED}");
    }

    #[test]
    fn a_link_sends_both_sections_again_only_once_they_changed() {
        let host = engaged_host();
        let mut watch = GoalWatch::default();
        assert!(watch.changed(host.reads()).is_some());
        host.clock.advance(RAN);
        assert!(watch.changed(host.reads()).is_none(), "{CLOCK_ALONE}");
        host.autopilot.record(decision(2));
        assert!(watch.changed(host.reads()).is_some(), "{DECISION_SENT}");
    }

    #[test_case(false; "goal_set_without_event")]
    #[test_case(true; "autopilot_engaged_without_event")]
    fn handle_mutations_wake_a_native_link(autopilot: bool) {
        future::block_on(async {
            let host = Handles::new();
            let changes = host.reads().changes();
            assert!(future::poll_once(changes.next()).await.is_none());
            if autopilot {
                host.autopilot.engage(true, None);
            } else {
                host.goal.set(CONDITION).unwrap();
            }
            assert!(future::poll_once(changes.next()).await.is_some());
        });
    }

    #[test_case(false; "checking")]
    #[test_case(true; "deferred")]
    fn a_copy_preserves_the_hosts_transient_goal_phase(deferred: bool) {
        let host = engaged_host();
        let goal = host.goal.snapshot().unwrap();
        let checking = host.goal.checking(goal.generation);
        if deferred {
            host.goal.defer();
        }
        let copy = Handles::new();
        let changes = copy.goal.watch();
        sent(&host.reads().sections())
            .mirror(&copy.goal, &copy.autopilot)
            .unwrap();
        assert_eq!(copy.goal.view(), host.goal.view());
        assert!(changes.try_recv().is_ok());
        drop(checking);
    }

    #[test_case(false; "older_host_without_phase")]
    #[test_case(true; "new_host_with_phase")]
    fn goal_phase_decodes_across_native_builds(present: bool) {
        let host = engaged_host();
        let mut wire = serde_json::to_value(host.reads().sections()).unwrap();
        if !present {
            wire["goal"].as_object_mut().unwrap().remove("phase");
        }
        let decoded: WireGoalSections = serde_json::from_value(wire).unwrap();
        assert_eq!(decoded.goal.phase, GoalPhase::Idle);
    }
}
