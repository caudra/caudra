//! How a paused space stops the work that runs in it, and how what would start by itself waits
//! while a space is held.

use std::pin::pin;
use std::time::Duration;

use caudra_config::limits::Refusal;
use caudra_config::spaces::SpaceContext;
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

/// Waits as long as `held` says that a space holds back what no person asked for.
pub(crate) async fn opened(held: impl Fn() -> bool) {
    while held() {
        Timer::after(LOOK).await;
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use caudra_storage::StateDir;
    use caudra_storage::id::SpaceId;
    use caudra_storage::sessions::SessionDatabase;
    use caudra_storage::spaces::{Space, SpaceSpend};
    use serde_json::{from_value, json};

    use super::*;
    use crate::cancel::CancelToken;

    const ACTOR: &str = "test";
    const SPENT: u64 = 10;
    const RAISED: u64 = 1_000;

    pub(crate) fn change(state: &StateDir, space: SpaceId, edit: impl FnOnce(&mut Space)) {
        let database = SessionDatabase::open_state(state).unwrap();
        database.spaces().update(space, None, ACTOR, edit).unwrap();
    }

    /// Pauses `space`, or lets it run again.
    pub(crate) fn pause(state: &StateDir, space: SpaceId, paused: bool) {
        change(state, space, |space| space.paused = paused);
    }

    /// Gives `space` a budget of `tokens` a month.
    fn budget(state: &StateDir, space: SpaceId, tokens: u64) {
        let limits = json!({"budget": {"tokens": tokens, "per": "month"}});
        change(state, space, |space| {
            space.limits = from_value(limits).unwrap();
        });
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
                    let context = SpaceContext::enter(state, None, space).unwrap();
                    context.charge(spent).unwrap();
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
