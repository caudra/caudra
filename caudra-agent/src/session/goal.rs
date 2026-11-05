//! How a goal a person sets is admitted, decided the same way by every front end. The front end
//! decides whether the session is busy, then starts the goal's first run itself when it is not.

use caudra_providers::Message;

use crate::autopilot::AutopilotHandle;
use crate::{GoalError, GoalHandle, GoalSnapshot, goal_kickoff_message};

/// Why a goal a person set was refused.
pub const GOAL_SUBMISSION_ERR: &str = "Could not set the submitted goal";

/// Makes `condition` the session's goal, ending an active one as replaced. A busy session
/// (`deferred`) owes the goal its first run once the work in hand settles, and a run that ends
/// meanwhile leaves it unjudged. A goal a person sets is never autopilot's.
pub fn admit(
    goal: &GoalHandle,
    autopilot: Option<&AutopilotHandle>,
    condition: &str,
    deferred: bool,
) -> Result<GoalSnapshot, GoalError> {
    let snapshot = if deferred {
        goal.set_pending_kickoff(condition)?
    } else {
        goal.set(condition)?
    };
    if let Some(autopilot) = autopilot {
        autopilot.drop_goal_ownership();
    }
    Ok(snapshot)
}

/// What the goal's first run reads before its condition, which is the run's prompt.
pub fn kickoff_preamble(condition: &str) -> Message {
    Message::synthetic(goal_kickoff_message(condition))
}

/// Whether autopilot, engaged along with `condition`, owns the session's goal: only when the
/// goal it asked for is the one the session now pursues.
pub fn autopilot_owns(goal: &GoalHandle, condition: &str) -> bool {
    goal.active_condition().as_deref() == Some(condition)
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const EARLIER: &str = "the tests pass";
    const LATER: &str = "the docs are written";

    #[test_case(false; "idle")]
    #[test_case(true; "busy")]
    fn a_goal_replaces_the_active_one_and_a_busy_session_owes_its_kickoff(deferred: bool) {
        let goal = GoalHandle::default();
        goal.set(EARLIER).unwrap();
        let autopilot = AutopilotHandle::default();
        autopilot.engage(true, Some(EARLIER.into()));

        admit(&goal, Some(&autopilot), LATER, deferred).unwrap();

        assert_eq!(goal.active_condition().as_deref(), Some(LATER));
        assert_eq!(goal.kickoff_pending(), deferred);
        assert!(!autopilot.owns_goal());
        assert!(autopilot_owns(&goal, LATER));
        assert!(!autopilot_owns(&goal, EARLIER));
    }

    #[test]
    fn a_refused_goal_keeps_the_active_one_and_autopilots_claim() {
        let goal = GoalHandle::default();
        goal.set(EARLIER).unwrap();
        let autopilot = AutopilotHandle::default();
        autopilot.engage(true, Some(EARLIER.into()));

        assert_eq!(
            admit(&goal, Some(&autopilot), "", false).unwrap_err(),
            GoalError::Empty
        );

        assert_eq!(goal.active_condition().as_deref(), Some(EARLIER));
        assert!(autopilot.owns_goal());
    }
}
