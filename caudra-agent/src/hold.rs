//! How a paused space stops the work that runs in it, and how what would start by itself waits
//! while a space is held.

use std::pin::pin;
use std::time::Duration;

use caudra_config::limits::Refusal;
use caudra_config::spaces::SpaceContext;
use caudra_providers::AgentError;
use futures_lite::future;
use smol::Timer;

use crate::cancel::CancelTrigger;

/// How often work asks whether its space still lets it run.
const LOOK: Duration = if cfg!(test) {
    Duration::from_millis(5)
} else {
    Duration::from_secs(1)
};

/// Ends once `space`, or one above it, is paused.
pub async fn paused(space: &SpaceContext) -> Refusal {
    loop {
        Timer::after(LOOK).await;
        if let Err(refusal @ Refusal::Paused { .. }) = space.check_running() {
            return refusal;
        }
    }
}

/// Runs `work` to its end, which `trigger` brings about early once `space` is
/// paused. Returns that pause beside what the work came to.
pub(crate) async fn until_paused<T>(
    space: &SpaceContext,
    trigger: CancelTrigger,
    work: impl Future<Output = T>,
) -> (T, Option<Refusal>) {
    let mut work = pin!(work);
    let first = future::or(async { Ok(work.as_mut().await) }, async {
        Err(paused(space).await)
    })
    .await;
    match first {
        Ok(done) => {
            trigger.disarm();
            (done, None)
        }
        Err(refusal) => {
            trigger.cancel();
            (work.await, Some(refusal))
        }
    }
}

/// What work that `pause` may have cut short came to. A person who `stopped` it meanwhile has the
/// last word.
pub(crate) fn settled<T>(
    result: Result<T, AgentError>,
    pause: Option<Refusal>,
    stopped: bool,
) -> Result<T, AgentError> {
    match pause {
        Some(refusal) if !stopped && matches!(result, Err(AgentError::Cancelled)) => {
            Err(refusal.into())
        }
        _ => result,
    }
}

/// Waits as long as `held` says that a space holds back what no person asked for.
pub(crate) async fn opened(held: impl Fn() -> bool) {
    while held() {
        Timer::after(LOOK).await;
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use caudra_config::limits::LevelOwner;
    use caudra_storage::StateDir;
    use caudra_storage::id::SpaceId;
    use caudra_storage::sessions::SessionDatabase;
    use caudra_storage::spaces::{Space, SpaceSpend};
    use serde_json::{Value, from_value, json};
    use test_case::test_case;

    use super::*;
    use crate::cancel::CancelToken;

    const ACTOR: &str = "test";
    const SPENT: u64 = 10;
    const RAISED: u64 = 1_000;
    const DOLLAR_MICROS: u64 = 1_000_000;
    const PAUSED: &str = "The task \"scout\" is paused";

    pub(crate) fn change(state: &StateDir, space: SpaceId, edit: impl FnOnce(&mut Space)) {
        let database = SessionDatabase::open_state(state).unwrap();
        database.spaces().update(space, None, ACTOR, edit).unwrap();
    }

    /// Pauses `space`, or lets it run again.
    pub(crate) fn pause(state: &StateDir, space: SpaceId, paused: bool) {
        change(state, space, |space| space.paused = paused);
    }

    pub(crate) fn limit(state: &StateDir, space: SpaceId, limits: Value) {
        change(state, space, |space| {
            space.limits = from_value(limits).unwrap();
        });
    }

    /// Gives `space` a budget of `tokens` a month.
    fn budget(state: &StateDir, space: SpaceId, tokens: u64) {
        let limits = json!({"budget": {"tokens": tokens, "per": "month"}});
        limit(state, space, limits);
    }

    fn spend(state: &StateDir, space: SpaceId, spent: SpaceSpend) {
        let context = SpaceContext::enter(state, None, space).unwrap();
        context.charge(spent).unwrap();
    }

    /// Gives `space` a budget in dollars that is spent, which a free model still passes.
    pub(crate) fn spend_dollars(state: &StateDir, space: SpaceId) {
        limit(state, space, json!({"budget": {"usd": 1, "per": "month"}}));
        let spent = SpaceSpend {
            micros: DOLLAR_MICROS,
            tokens: 0,
        };
        spend(state, space, spent);
    }

    /// What holds a space back.
    #[derive(Clone, Copy)]
    pub(crate) enum Hold {
        Pause,
        SpentBudget,
    }

    impl Hold {
        pub(crate) fn begin(self, state: &StateDir, space: SpaceId) {
            match self {
                Self::Pause => pause(state, space, true),
                Self::SpentBudget => {
                    budget(state, space, SPENT);
                    let spent = SpaceSpend {
                        micros: 0,
                        tokens: SPENT,
                    };
                    spend(state, space, spent);
                }
            }
        }

        /// Resumes `space`, or raises its budget.
        pub(crate) fn end(self, state: &StateDir, space: SpaceId) {
            match self {
                Self::Pause => pause(state, space, false),
                Self::SpentBudget => budget(state, space, RAISED),
            }
        }
    }

    #[test_case(Err(AgentError::Cancelled), true, false => Err(PAUSED.into()); "cut_short")]
    #[test_case(Err(AgentError::Cancelled), true, true => Err(AgentError::Cancelled.to_string()); "stopped_by_a_person_too")]
    #[test_case(Err(AgentError::Cancelled), false, false => Err(AgentError::Cancelled.to_string()); "not_paused")]
    #[test_case(Ok(()), true, false => Ok(()); "done_as_the_pause_came")]
    fn a_pause_accounts_for_what_it_cut_short(
        result: Result<(), AgentError>,
        paused: bool,
        stopped: bool,
    ) -> Result<(), String> {
        let by = LevelOwner::Task("scout".into());
        let pause = paused.then_some(Refusal::Paused { by });
        settled(result, pause, stopped).map_err(|error| error.to_string())
    }

    /// What the work handed its token to may outlive it.
    #[test]
    fn work_that_ends_first_keeps_its_token() {
        let space = SpaceContext::detached();
        let (trigger, token) = CancelToken::new();
        let ended = smol::block_on(until_paused(&space, trigger, async {}));
        assert_eq!(ended, ((), None));
        assert!(!token.is_cancelled());
    }
}
