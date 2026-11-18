use agent_client_protocol_schema::v1::SessionId;
use caudra_agent::GoalHandle;
use caudra_agent::agent::GoalView;
use caudra_agent::autopilot::{AutopilotHandle, AutopilotView};
use caudra_agent::native::GoalChanges;
#[cfg(test)]
use caudra_agent::native::GoalReads;
use serde::Serialize;
use serde_json::json;

use crate::outbound::Outbound;

pub(crate) const GOAL_STATE_FEATURE: &str = "goal/state";
pub(crate) const META_GOAL_STATE: &str = "goalState";
pub(crate) const GOAL_STATE_METHOD: &str = "_caudra/goal/state";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GoalState {
    revision: u64,
    goal: Option<GoalView>,
    autopilot: AutopilotView,
}

impl GoalState {
    pub(crate) fn read(goal: &GoalHandle, autopilot: Option<&AutopilotHandle>) -> Self {
        loop {
            let (goal_revision, view) = goal.versioned_view();
            let (autopilot_revision, autopilot) = autopilot
                .map(AutopilotHandle::versioned_view)
                .unwrap_or_default();
            if goal.revision() == goal_revision {
                return Self {
                    revision: goal_revision.max(autopilot_revision),
                    goal: view,
                    autopilot,
                };
            }
        }
    }

    pub(crate) fn notify(&self, outbound: &Outbound, session_id: &SessionId) {
        outbound.notify_structured(
            GOAL_STATE_METHOD,
            json!({
                "sessionId": session_id,
                "revision": self.revision,
                "goal": self.goal,
                "autopilot": self.autopilot,
            }),
        );
    }
}

pub(crate) struct GoalWatch {
    goal: GoalHandle,
    autopilot: Option<AutopilotHandle>,
    changes: GoalChanges,
    told: GoalState,
}

impl GoalWatch {
    #[cfg(test)]
    pub(crate) fn new(goal: GoalHandle, autopilot: Option<AutopilotHandle>) -> Self {
        let changes = GoalReads {
            goal: &goal,
            autopilot: autopilot.as_ref(),
        }
        .changes();
        Self::subscribed(goal, autopilot, changes)
    }

    pub(crate) fn subscribed(
        goal: GoalHandle,
        autopilot: Option<AutopilotHandle>,
        changes: GoalChanges,
    ) -> Self {
        let told = GoalState {
            revision: 0,
            goal: None,
            autopilot: AutopilotView::default(),
        };
        Self {
            goal,
            autopilot,
            changes,
            told,
        }
    }

    pub(crate) async fn run(mut self, outbound: Outbound, session_id: SessionId) {
        loop {
            let now = GoalState::read(&self.goal, self.autopilot.as_ref());
            if self.told != now {
                now.notify(&outbound, &session_id);
                self.told = now;
            }
            self.changes.next().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::pin::pin;

    use caudra_agent::GoalHandle;
    use caudra_agent::agent::GoalPhase;
    use caudra_agent::autopilot::AutopilotHandle;
    use caudra_agent::native::GoalReads;
    use caudra_storage::autopilot::{AutopilotEnd, AutopilotStopper};
    use serde_json::json;
    use smol::future;
    use test_case::test_case;

    use super::{GOAL_STATE_METHOD, GoalState, GoalWatch};
    use crate::asks::ClientProfile;
    use crate::methods::session_meta;
    use crate::outbound::Outbound;
    use crate::test_support::TestServer;

    const CONDITION: &str = "all parser tests pass";
    const REPLACEMENT: &str = "all formatter tests pass";
    const SESSION: &str = "goal-session";
    const STOPPED: AutopilotEnd = AutopilotEnd::Stopped {
        by: AutopilotStopper::Command,
    };

    #[test_case(false; "plain_client")]
    #[test_case(true; "structured_client")]
    fn goal_notifications_follow_shared_handles_without_agent_events(structured: bool) {
        smol::block_on(async {
            let goal = GoalHandle::default();
            let autopilot = AutopilotHandle::default();
            let watch = GoalWatch::new(goal.clone(), Some(autopilot.clone()));
            let (outbound, frames) = Outbound::channel();
            outbound.structured(structured);
            let mut watching = pin!(watch.run(outbound, SESSION.into()));
            assert!(future::poll_once(watching.as_mut()).await.is_none());
            assert!(frames.is_empty());
            for condition in [CONDITION, REPLACEMENT] {
                goal.set(condition).unwrap();
                autopilot.engage(true, Some(condition.into()));
                assert!(future::poll_once(watching.as_mut()).await.is_none());
                if structured {
                    let message = frames.try_recv().unwrap().message();
                    assert_eq!(message["method"], GOAL_STATE_METHOD);
                    assert_eq!(message["params"]["sessionId"], SESSION);
                    assert_eq!(message["params"]["goal"]["condition"], condition);
                    assert_eq!(
                        message["params"]["autopilot"],
                        json!({"engaged": true, "ownsGoal": true})
                    );
                }
                assert!(frames.is_empty());
            }
            autopilot.drop_goal_ownership();
            assert!(future::poll_once(watching.as_mut()).await.is_none());
            if structured {
                assert_eq!(
                    frames.try_recv().unwrap().message()["params"]["autopilot"],
                    json!({"engaged": true, "ownsGoal": false})
                );
            }
            goal.clear();
            autopilot.end(STOPPED);
            assert!(future::poll_once(watching.as_mut()).await.is_none());
            if structured {
                assert_eq!(
                    frames.try_recv().unwrap().message()["params"],
                    json!({
                        "sessionId": SESSION, "goal": null,
                        "revision": GoalState::read(&goal, Some(&autopilot)).revision,
                        "autopilot": {"engaged": false, "ownsGoal": false}
                    })
                );
            }
            assert!(frames.is_empty());
        });
    }

    #[test_case(false; "running")]
    #[test_case(true; "kickoff_pending")]
    fn native_mirrors_seed_the_same_goal_state(pending: bool) {
        let goal = GoalHandle::default();
        let autopilot = AutopilotHandle::default();
        if pending {
            goal.set_pending_kickoff(CONDITION).unwrap();
        } else {
            goal.set(CONDITION).unwrap();
        }
        autopilot.engage(true, Some(CONDITION.into()));
        let copy = GoalHandle::default();
        let copied_autopilot = AutopilotHandle::default();
        GoalReads {
            goal: &goal,
            autopilot: Some(&autopilot),
        }
        .sections()
        .mirror(&copy, &copied_autopilot)
        .unwrap();
        let state = GoalState::read(&copy, Some(&copied_autopilot));
        let original = GoalState::read(&goal, Some(&autopilot));
        assert_eq!(state.goal, original.goal);
        assert_eq!(state.autopilot, original.autopilot);
        assert_eq!(
            state.goal.unwrap().phase,
            if pending {
                GoalPhase::Waiting
            } else {
                GoalPhase::Idle
            }
        );
    }

    #[test_case(false; "mutation_before_pump_creation")]
    #[test_case(true; "mutation_before_pump_start")]
    fn a_snapshot_handoff_never_loses_the_change_after_meta(subscribed: bool) {
        smol::block_on(async {
            let test = TestServer::with_session();
            let goal = test.session().owner.handle().goal.clone();
            goal.set(CONDITION).unwrap();
            let meta = session_meta(
                test.session(),
                None,
                &ClientProfile {
                    structured: true,
                    ..ClientProfile::default()
                },
            );
            assert!(test.session().goal_changes.get().is_some());
            let make_watch =
                || GoalWatch::subscribed(goal.clone(), None, test.session().goal_changes());
            let watch = subscribed.then(make_watch);
            goal.set(REPLACEMENT).unwrap();
            let watch = watch.unwrap_or_else(make_watch);
            let (outbound, frames) = Outbound::channel();
            outbound.structured(true);
            let mut watching = pin!(watch.run(outbound, SESSION.into()));
            assert!(future::poll_once(watching.as_mut()).await.is_none());
            let message = frames.try_recv().unwrap().message();
            assert_eq!(message["params"]["goal"]["condition"], REPLACEMENT);
            assert!(
                message["params"]["revision"].as_u64().unwrap()
                    > meta["caudra"]["goalState"]["revision"].as_u64().unwrap()
            );
            assert!(frames.is_empty());
        });
    }

    #[test_case(false; "goal_only")]
    #[test_case(true; "autopilot_ownership")]
    fn revisions_order_goal_and_autopilot_snapshots(autopilot_change: bool) {
        let goal = GoalHandle::default();
        let autopilot = AutopilotHandle::default();
        let empty = GoalState::read(&goal, Some(&autopilot));
        goal.set(CONDITION).unwrap();
        let first = GoalState::read(&goal, Some(&autopilot));
        if autopilot_change {
            autopilot.engage(true, None);
        } else {
            goal.set(REPLACEMENT).unwrap();
        }
        let second = GoalState::read(&goal, Some(&autopilot));
        assert!(empty.revision < first.revision);
        assert!(first.revision < second.revision);
        assert_eq!(second, GoalState::read(&goal, Some(&autopilot)));
    }
}
