use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use caudra_storage::id::SessionId;
use caudra_storage::shell_runs::reading::SessionContext;

const RECENT_RUNS: usize = 5;
const MAX_SESSIONS: usize = 256;

/// The last few runs each session finished, so a call can be read with what
/// its session had just been doing.
#[derive(Default)]
pub(super) struct Sessions(HashMap<SessionId, VecDeque<Finished>>);

struct Finished {
    at: Instant,
    elapsed_ms: u64,
}

impl Sessions {
    pub(super) fn context(&self, session: SessionId, now: Instant) -> Option<SessionContext> {
        let runs = self.0.get(&session)?;
        let previous = runs.back()?;
        Some(SessionContext {
            previous_ms: previous.elapsed_ms,
            idle_ms: millis(now.saturating_duration_since(previous.at)),
            longest_ms: runs.iter().map(|run| run.elapsed_ms).max()?,
        })
    }

    pub(super) fn record(&mut self, session: SessionId, at: Instant, elapsed_ms: u64) {
        if self.0.len() >= MAX_SESSIONS && !self.0.contains_key(&session) {
            self.forget_stalest();
        }
        let runs = self.0.entry(session).or_default();
        if runs.len() == RECENT_RUNS {
            runs.pop_front();
        }
        runs.push_back(Finished { at, elapsed_ms });
    }

    /// Forgets the session whose newest run finished longest ago.
    fn forget_stalest(&mut self) {
        let stalest = self
            .0
            .iter()
            .min_by_key(|(_, runs)| runs.back().map(|run| run.at))
            .map(|(session, _)| *session);
        if let Some(session) = stalest {
            self.0.remove(&session);
        }
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use caudra_storage::id::SessionId;
    use caudra_storage::shell_runs::reading::SessionContext;

    use super::{MAX_SESSIONS, RECENT_RUNS, Sessions};

    const SHORT_MS: u64 = 2_000;
    const LONG_MS: u64 = 180_000;
    const IDLE: Duration = Duration::from_secs(40);
    const STEP: Duration = Duration::from_secs(1);

    #[test]
    fn a_session_without_finished_runs_has_no_context() {
        let mut sessions = Sessions::default();
        let now = Instant::now();
        sessions.record(SessionId::generate(), now, SHORT_MS);
        assert_eq!(sessions.context(SessionId::generate(), now), None);
    }

    #[test]
    fn context_names_the_previous_run_and_the_longest() {
        let mut sessions = Sessions::default();
        let session = SessionId::generate();
        let start = Instant::now();
        sessions.record(session, start, LONG_MS);
        sessions.record(session, start + STEP, SHORT_MS);
        let context = sessions.context(session, start + STEP + IDLE);
        assert_eq!(
            context,
            Some(SessionContext {
                previous_ms: SHORT_MS,
                idle_ms: IDLE.as_millis() as u64,
                longest_ms: LONG_MS,
            })
        );
    }

    #[test]
    fn only_the_last_few_runs_count_toward_the_longest() {
        let mut sessions = Sessions::default();
        let session = SessionId::generate();
        let start = Instant::now();
        sessions.record(session, start, LONG_MS);
        let mut at = start;
        for _ in 0..RECENT_RUNS {
            at += STEP;
            sessions.record(session, at, SHORT_MS);
        }
        let context = sessions.context(session, at).unwrap();
        assert_eq!(context.longest_ms, SHORT_MS);
    }

    #[test]
    fn a_new_session_past_the_cap_forgets_the_stalest() {
        let mut sessions = Sessions::default();
        let start = Instant::now();
        let refreshed = SessionId::generate();
        sessions.record(refreshed, start, SHORT_MS);
        let mut at = start;
        let others: Vec<SessionId> = (1..MAX_SESSIONS).map(|_| SessionId::generate()).collect();
        for session in &others {
            at += STEP;
            sessions.record(*session, at, SHORT_MS);
        }
        sessions.record(refreshed, at, SHORT_MS);
        let newest = SessionId::generate();
        sessions.record(newest, at + STEP, SHORT_MS);
        assert!(sessions.context(refreshed, at).is_some());
        assert!(sessions.context(others[0], at).is_none());
        assert!(
            others[1..]
                .iter()
                .all(|session| sessions.context(*session, at).is_some())
        );
        assert!(sessions.context(newest, at).is_some());
    }
}
