//! The point after which an app's call through a connection sends nothing: its deadline, or the
//! moment whoever waits for it gives up. Giving up tells the caller whether a request may have
//! gone out already, which decides whether a write's outcome is known.

use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Instant;

use crate::IntegrationError;

const OPEN: u8 = 0;
const SENDING: u8 = 1;
const CUT_BEFORE_SENDING: u8 = 2;
const CUT_AFTER_SENDING: u8 = 3;
pub const CUT_OFF: &str = "The call ran out of time or was cancelled before it was sent";

pub struct Cutoff {
    deadline: Instant,
    state: AtomicU8,
}

impl Cutoff {
    pub fn new(deadline: Instant) -> Self {
        Self {
            deadline,
            state: AtomicU8::new(OPEN),
        }
    }

    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    /// Lets no request out from now on. True when one may have gone out before.
    pub fn cut(&self) -> bool {
        let before = self
            .state
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |state| {
                Some(match state {
                    OPEN | CUT_BEFORE_SENDING => CUT_BEFORE_SENDING,
                    _ => CUT_AFTER_SENDING,
                })
            })
            .unwrap_or_else(|state| state);
        matches!(before, SENDING | CUT_AFTER_SENDING)
    }

    /// Whether the cutoff passed, so a wait for a request slot should end.
    pub(crate) fn passed(&self) -> bool {
        Instant::now() >= self.deadline
            || matches!(
                self.state.load(Ordering::SeqCst),
                CUT_BEFORE_SENDING | CUT_AFTER_SENDING
            )
    }

    /// Claims the right to send one request, refused once the cutoff passed. Whoever sends for
    /// an app's call claims right before each request goes out.
    pub fn claim(&self) -> Result<(), IntegrationError> {
        if Instant::now() >= self.deadline {
            self.cut();
        }
        self.state
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |state| {
                matches!(state, OPEN | SENDING).then_some(SENDING)
            })
            .map(drop)
            .map_err(|_| IntegrationError::Unreachable(CUT_OFF.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const LATER: Duration = Duration::from_secs(60);

    #[test]
    fn a_cut_before_any_claim_says_nothing_was_sent_and_refuses_every_claim() {
        let cutoff = Cutoff::new(Instant::now() + LATER);

        assert!(!cutoff.cut());
        assert!(cutoff.claim().is_err());
        assert!(!cutoff.cut());
    }

    #[test]
    fn a_cut_after_a_claim_says_a_request_may_have_gone_out() {
        let cutoff = Cutoff::new(Instant::now() + LATER);
        cutoff.claim().unwrap();

        assert!(cutoff.cut());
        assert!(cutoff.claim().is_err());
        assert!(cutoff.cut());
    }

    #[test]
    fn a_claim_past_the_deadline_is_refused() {
        let cutoff = Cutoff::new(Instant::now());

        assert_eq!(
            cutoff.claim(),
            Err(IntegrationError::Unreachable(CUT_OFF.to_owned()))
        );
        assert!(!cutoff.cut());
    }
}
