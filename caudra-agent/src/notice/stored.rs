//! The notices a session's logs drew while it ran, placed among its restored transcript: the
//! goal log's checks and cleared goals, the autopilot log's engagements and decisions, and the
//! provider account switches.

use std::fmt;
use std::iter;

use caudra_providers::HistoryItem;
use caudra_storage::StateDir;
use caudra_storage::autopilot::{StoredAutopilotDecision, StoredAutopilotEngagement};
use caudra_storage::goal_log::{GoalEnd, StoredGoalEvaluation, StoredGoalRecord};
use caudra_storage::id::SessionId;
use caudra_storage::provider_account_switches::StoredProviderAccountSwitch;
use caudra_storage::sessions::{SessionDatabase, SessionError};
use tracing::warn;

use super::SessionNotice;
use super::autopilot::{ENGAGED_ROW, autopilot_row, decision_notice, ended_row};
use super::goal::{cleared_notice, stored_evaluation_notice};
use super::provider_accounts::stored_switch_notice;

/// How much older than a log row the item its count points at may be before the count is
/// distrusted. A row is counted a few items late at most, which is seconds; a count from a
/// shortened transcript is off by days.
const STALE_LOG_ANCHOR_MS: u64 = 60 * 60 * 1000;
const GOAL_LOG: &str = "goal";
const AUTOPILOT_LOG: &str = "autopilot";
const PROVIDER_ACCOUNT_SWITCH_LOG: &str = "provider account switches";

/// A logged notice and where it goes: after the first `position` transcript items.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredNotice {
    pub position: usize,
    /// Unix milliseconds.
    pub at_ms: u64,
    pub notice: SessionNotice,
    pub source: NoticeSource,
}

/// The log row a notice was drawn from, named as the live event that drew it names it where
/// that event can, so a front end shown both can tell they are one row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeSource {
    /// A goal check, by its seq: a verdict that took effect, a failure that stood, or the end
    /// its verdict made.
    GoalCheck(u64),
    /// A goal the run cleared after an error, by its number.
    GoalCleared(u32),
    Engaged(u32),
    Ended(u32),
    AutopilotDecision(u64),
    ProviderAccountSwitch(u64),
}

impl fmt::Display for NoticeSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::GoalCheck(seq) => write!(f, "goal:{seq}"),
            Self::GoalCleared(goal) => write!(f, "goal_cleared:{goal}"),
            Self::Engaged(engagement) => write!(f, "autopilot:{engagement}:engaged"),
            Self::Ended(engagement) => write!(f, "autopilot:{engagement}:ended"),
            Self::AutopilotDecision(seq) => write!(f, "autopilot_decision:{seq}"),
            Self::ProviderAccountSwitch(seq) => write!(f, "account_switch:{seq}"),
        }
    }
}

/// The session logs that hold notices.
#[derive(Debug, Default)]
pub struct NoticeLogs {
    pub decisions: Vec<StoredAutopilotDecision>,
    pub engagements: Vec<StoredAutopilotEngagement>,
    pub evaluations: Vec<StoredGoalEvaluation>,
    pub goals: Vec<StoredGoalRecord>,
    pub switches: Vec<StoredProviderAccountSwitch>,
}

/// Where a restored log row goes among an engagement's others at the same history length: its
/// start ahead of its decisions, and its end after them.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum AutopilotRow {
    Engaged,
    Decision,
    Ended,
}

/// A log is a record, so a session whose `log` cannot be read resumes without it.
fn read_log<T>(
    database: &SessionDatabase,
    session_id: SessionId,
    log: &'static str,
    read: impl FnOnce(&SessionDatabase, SessionId) -> Result<Vec<T>, SessionError>,
) -> Vec<T> {
    read(database, session_id).unwrap_or_else(|error| {
        warn!(%error, %session_id, log, "log unreadable; resuming without it");
        Vec::new()
    })
}

impl NoticeLogs {
    /// Every log of `session_id`, each one that cannot be read left empty.
    pub fn load(storage: &StateDir, session_id: SessionId) -> Self {
        match SessionDatabase::open(storage) {
            Ok(database) => Self::read(&database, session_id),
            Err(error) => {
                warn!(%error, %session_id, "session logs unreadable; resuming without them");
                Self::default()
            }
        }
    }

    /// Every log of `session_id` on `database`, each one that cannot be read left empty.
    pub fn read(database: &SessionDatabase, session_id: SessionId) -> Self {
        Self {
            decisions: read_log(
                database,
                session_id,
                AUTOPILOT_LOG,
                SessionDatabase::load_autopilot_decisions,
            ),
            engagements: read_log(
                database,
                session_id,
                AUTOPILOT_LOG,
                SessionDatabase::load_autopilot_engagements,
            ),
            evaluations: read_log(
                database,
                session_id,
                GOAL_LOG,
                SessionDatabase::load_goal_evaluations,
            ),
            goals: read_log(database, session_id, GOAL_LOG, SessionDatabase::load_goals),
            switches: read_log(
                database,
                session_id,
                PROVIDER_ACCOUNT_SWITCH_LOG,
                SessionDatabase::load_provider_account_switches,
            ),
        }
    }

    /// The notices among `items`, in transcript order, rows at one place in the order they were
    /// made. Each comes at the history length its log recorded, or later when that count is
    /// stale (see [`log_row_position`]).
    pub fn place(&self, items: &[HistoryItem]) -> Vec<StoredNotice> {
        self.place_in(items, 0)
    }

    /// Whether no log holds a row.
    pub fn is_empty(&self) -> bool {
        self.decisions.is_empty()
            && self.engagements.is_empty()
            && self.evaluations.is_empty()
            && self.goals.is_empty()
            && self.switches.is_empty()
    }

    /// [`Self::place`] among `items` that start at transcript item `archived`, as they do after
    /// a compaction left the first `archived` out. A row logged among those is left out too.
    pub fn place_in(&self, items: &[HistoryItem], archived: usize) -> Vec<StoredNotice> {
        let decisions = self.decisions.iter().map(|decision| {
            let order = (
                decision.history_len,
                decision.engagement.unwrap_or_default(),
                AutopilotRow::Decision,
            );
            let source = NoticeSource::AutopilotDecision(decision.seq);
            (order, decision.at_ms, decision_notice(decision), source)
        });
        let engagements = self.engagements.iter().flat_map(|engagement| {
            let number = engagement.engagement;
            let engaged = (
                (
                    engagement.engaged_history_len,
                    number,
                    AutopilotRow::Engaged,
                ),
                engagement.engaged_at_ms,
                autopilot_row(ENGAGED_ROW.to_owned()),
                NoticeSource::Engaged(number),
            );
            let ended = engagement
                .ended_history_len
                .zip(engagement.end.as_ref())
                .map(|(history_len, end)| {
                    (
                        (history_len, number, AutopilotRow::Ended),
                        engagement.ended_at_ms.unwrap_or(engagement.engaged_at_ms),
                        autopilot_row(ended_row(end, engagement)),
                        NoticeSource::Ended(number),
                    )
                });
            iter::once(engaged).chain(ended)
        });
        let mut autopilot: Vec<_> = decisions.chain(engagements).collect();
        autopilot.sort_by(|(left, ..), (right, ..)| left.cmp(right));
        let autopilot = autopilot
            .into_iter()
            .map(|((history_len, ..), at_ms, notice, source)| (history_len, at_ms, notice, source));
        let evaluations = self.evaluations.iter().filter_map(|evaluation| {
            let notice = stored_evaluation_notice(evaluation)?;
            let source = NoticeSource::GoalCheck(evaluation.seq);
            Some((evaluation.history_len, evaluation.at_ms, notice, source))
        });
        let cleared = self.goals.iter().filter_map(|goal| {
            let Some(GoalEnd::Error { message }) = &goal.end else {
                return None;
            };
            Some((
                goal.ended_history_len?,
                goal.ended_at_ms?,
                cleared_notice(&goal.condition, message),
                NoticeSource::GoalCleared(goal.goal),
            ))
        });
        let switches = self.switches.iter().map(|switch| {
            (
                switch.history_len,
                switch.at_ms,
                stored_switch_notice(switch),
                NoticeSource::ProviderAccountSwitch(switch.seq),
            )
        });
        let mut placed: Vec<_> = autopilot
            .chain(evaluations)
            .chain(cleared)
            .chain(switches)
            .filter_map(|(history_len, at_ms, notice, source)| {
                Some(StoredNotice {
                    position: log_row_position(items, history_len.checked_sub(archived)?, at_ms),
                    at_ms,
                    notice,
                    source,
                })
            })
            .collect();
        placed.sort_by_key(|stored| (stored.position, stored.at_ms));
        placed
    }
}

/// The notices `session_id`'s logs hold, placed among `items`, its restored transcript.
pub fn stored_notices(
    storage: &StateDir,
    session_id: SessionId,
    items: &[HistoryItem],
) -> Vec<StoredNotice> {
    NoticeLogs::load(storage, session_id).place(items)
}

/// Where a row the session logged at `at_ms`, when it held `history_len` transcript items, goes
/// among `items`. The count is kept unless the item it points at is more than
/// [`STALE_LOG_ANCHOR_MS`] older than the row: older builds lost turns at a compaction, so a
/// session reopened after one counted from a shortened transcript. Such a row goes after the
/// last item made by its time instead, never before its count.
pub fn log_row_position(items: &[HistoryItem], history_len: usize, at_ms: u64) -> usize {
    let created = |item: &HistoryItem| item.id.created_ms().unwrap_or_default();
    let stale = items
        .get(history_len)
        .is_some_and(|item| created(item).saturating_add(STALE_LOG_ANCHOR_MS) < at_ms);
    if !stale {
        return history_len;
    }
    items
        .partition_point(|item| created(item) <= at_ms)
        .max(history_len)
}

#[cfg(test)]
mod tests {
    use caudra_storage::autopilot::{AutopilotEnd, AutopilotStopper};
    use caudra_storage::goal_log::GoalEvaluationOutcome;
    use caudra_storage::sessions::StoredTokenUsage;

    use super::*;
    use crate::GoalVerdict;
    use crate::notice::NoticeKind;

    const REASON: &str = "the suite still fails";
    const CONDITION: &str = "the tests pass";
    const MESSAGE: &str = "provider unavailable";
    const SWITCH: &str = "Switched Anthropic account personal → work: you selected work.";
    const EARLY_MS: u64 = 1_000;
    const LATE_MS: u64 = 2_000;

    fn evaluation(history_len: usize, at_ms: u64) -> StoredGoalEvaluation {
        StoredGoalEvaluation {
            seq: 1,
            goal: 1,
            evaluation: 1,
            started_at_ms: at_ms,
            at_ms,
            history_len,
            verdict: Some(GoalVerdict::NotMet.to_string()),
            reason: REASON.into(),
            outcome: GoalEvaluationOutcome::Applied,
            model: None,
            usage: None,
            cost: None,
        }
    }

    fn engagement(history_len: usize, at_ms: u64) -> StoredAutopilotEngagement {
        StoredAutopilotEngagement {
            engagement: 1,
            engaged_at_ms: at_ms,
            engaged_history_len: history_len,
            goal: None,
            owns_goal: false,
            ended_at_ms: Some(at_ms),
            ended_history_len: Some(history_len),
            end: Some(AutopilotEnd::Stopped {
                by: AutopilotStopper::Command,
            }),
            continuations: 0,
            cost_usd: 0.0,
            subscription_cost_usd: 0.0,
            elapsed_ms: 0,
            retries: 0,
        }
    }

    fn cleared(history_len: usize, at_ms: u64) -> StoredGoalRecord {
        StoredGoalRecord {
            goal: 1,
            condition: CONDITION.into(),
            set_at_ms: 0,
            set_history_len: 0,
            ended_history_len: Some(history_len),
            ended_at_ms: Some(at_ms),
            end: Some(GoalEnd::Error {
                message: MESSAGE.into(),
            }),
            evaluations: 0,
            elapsed_ms: 0,
            usage: StoredTokenUsage::default(),
            cost_usd: 0.0,
            subscription_cost_usd: 0.0,
        }
    }

    fn switch(history_len: usize, at_ms: u64) -> StoredProviderAccountSwitch {
        StoredProviderAccountSwitch {
            seq: 0,
            at_ms,
            history_len,
            provider: String::new(),
            from_provider_account: String::new(),
            to_provider_account: String::new(),
            summary: SWITCH.into(),
        }
    }

    #[test]
    fn notices_go_in_history_order_then_by_time() {
        let logs = NoticeLogs {
            engagements: vec![engagement(1, LATE_MS)],
            evaluations: vec![evaluation(2, EARLY_MS)],
            goals: vec![cleared(1, EARLY_MS)],
            switches: vec![switch(0, LATE_MS)],
            ..NoticeLogs::default()
        };

        let placed: Vec<_> = logs
            .place(&[])
            .into_iter()
            .map(|stored| (stored.position, stored.notice.kind))
            .collect();

        assert_eq!(
            placed,
            [
                (0, NoticeKind::ProviderAccountSwitched),
                (1, NoticeKind::GoalCleared),
                (1, NoticeKind::Autopilot),
                (1, NoticeKind::Autopilot),
                (2, NoticeKind::GoalEvaluation),
            ]
        );
    }
}
