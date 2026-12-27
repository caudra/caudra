//! What each session a shared host runs is doing, told to whoever shows it:
//! a turn running, a question or permission request waiting on an answer, a
//! provider that gives a conversation no answers,
//! the subagents still running, the main agent's todo list, and whether it
//! plans or builds.

use std::collections::HashMap;
use std::mem;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use agent_client_protocol_schema::v1::SessionId;
use caudra_agent::ProviderStall;
use caudra_link::todos::TodoSummary;
use caudra_terminal_host::status::{
    BlockKind, PaneMode, PaneShell, PaneState, PaneSubagent, RequestDelay, SessionStall,
    StalledSubagent,
};
use serde::{Deserialize, Serialize};

/// What one session is doing, as it changes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionActivity {
    pub session: String,
    pub state: PaneState,
    /// Oldest first.
    pub subagents: Vec<PaneSubagent>,
    /// The shell commands still running, in a turn or in the background,
    /// oldest first.
    pub shells: Vec<PaneShell>,
    /// The list the main agent last committed, `None` while it never wrote
    /// one. An emptied list is an empty summary.
    pub todos: Option<TodoSummary>,
    pub mode: PaneMode,
    /// Why the main agent's request takes unusually long, if it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<RequestDelay>,
    /// The provider that gives the main agent no answers, else the one that
    /// gives the oldest stuck subagent none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stall: Option<SessionStall>,
}

/// What a sink hears of one session: what it does each time that changes,
/// then that it ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActivityChange {
    Doing(Box<SessionActivity>),
    /// The session closed and stopped, so nothing more is told of it.
    Ended {
        session: String,
    },
}

/// Takes each change. It is called under the session's own lock, or in the
/// host's loop, so it only hands the change on.
pub type ActivitySink = Arc<dyn Fn(ActivityChange) + Send + Sync>;

/// One session's activity and what its sink was last told.
pub(crate) struct Activity {
    session: SessionId,
    sink: ActivitySink,
    subagents: Vec<PaneSubagent>,
    /// What stalls the main agent, and each subagent by task id.
    stall: Option<ProviderStall>,
    stalled_subagents: HashMap<String, ProviderStall>,
    /// Whether each agent task the session's runtime lists runs in the
    /// background, by task id.
    modes: HashMap<String, bool>,
    told: Option<(PaneState, Vec<PaneShell>, Option<RequestDelay>)>,
    /// Whether a subagent started or ended, or a stall, the todo list or the
    /// mode changed, since the sink was last told.
    moved: bool,
}

impl Activity {
    pub(crate) fn new(session: SessionId, sink: ActivitySink) -> Self {
        Self {
            session,
            sink,
            subagents: Vec::new(),
            stall: None,
            stalled_subagents: HashMap::new(),
            modes: HashMap::new(),
            told: None,
            moved: false,
        }
    }

    pub(crate) fn listed_changed(&mut self) {
        self.moved = true;
    }

    pub(crate) fn subagent_started(&mut self, id: &str, name: &str) {
        if self.subagents.iter().any(|subagent| subagent.id == id) {
            return;
        }
        self.subagents.push(PaneSubagent {
            id: id.to_owned(),
            name: name.to_owned(),
            started_at_ms: wall_ms(),
            background: self.modes.get(id).copied(),
        });
        self.moved = true;
    }

    /// Takes `modes`, whether each agent task runs in the background, as the
    /// session's runtime lists them now.
    pub(crate) fn subagent_modes(&mut self, modes: HashMap<String, bool>) {
        for subagent in &mut self.subagents {
            let background = modes.get(&subagent.id).copied();
            self.moved |= subagent.background != background;
            subagent.background = background;
        }
        self.modes = modes;
    }

    /// Whether a subagent the session started still runs.
    pub(crate) fn running(&self) -> bool {
        !self.subagents.is_empty()
    }

    pub(crate) fn subagent_ended(&mut self, id: &str) {
        let before = self.subagents.len();
        self.subagents.retain(|subagent| subagent.id != id);
        self.moved |= self.subagents.len() != before;
        self.stalled_subagents.remove(id);
    }

    /// Takes what stalls the main agent, or `subagent` while it runs, `None`
    /// once nothing does.
    pub(crate) fn stalled(&mut self, subagent: Option<&str>, stall: Option<&ProviderStall>) {
        let before = match (subagent, stall) {
            (None, stall) => mem::replace(&mut self.stall, stall.cloned()),
            (Some(id), None) => self.stalled_subagents.remove(id),
            (Some(id), Some(stall)) => {
                if self.subagents.iter().all(|subagent| subagent.id != id) {
                    return;
                }
                self.stalled_subagents.insert(id.to_owned(), stall.clone())
            }
        };
        self.moved |= before.as_ref() != stall;
    }

    /// The main agent's stall, else that of the oldest stuck subagent.
    fn first_stall(&self) -> Option<SessionStall> {
        let stuck = usize::from(self.stall.is_some()) + self.stalled_subagents.len();
        let (stall, subagent) = match &self.stall {
            Some(stall) => (stall, None),
            None => self.subagents.iter().find_map(|subagent| {
                let stall = self.stalled_subagents.get(&subagent.id)?;
                Some((
                    stall,
                    Some(StalledSubagent {
                        id: subagent.id.clone(),
                        name: subagent.name.clone(),
                    }),
                ))
            })?,
        };
        Some(SessionStall {
            provider: stall.provider.clone(),
            cause: stall.cause,
            until_ms: stall.until_ms,
            subagent,
            more: stuck - 1,
        })
    }

    pub(crate) fn is_stalled(&self) -> bool {
        self.stall.is_some() || !self.stalled_subagents.is_empty()
    }

    /// Tells the sink `state`, the `shells` that run, `todos`, `mode` and
    /// what delays the `request`, unless it was told the state, the shells and
    /// the delay already and nothing it lists moved since.
    pub(crate) fn tell(
        &mut self,
        state: PaneState,
        shells: &[PaneShell],
        todos: Option<&TodoSummary>,
        mode: PaneMode,
        request: Option<RequestDelay>,
    ) {
        if self
            .told
            .as_ref()
            .is_some_and(|told| told.0 == state && told.1 == shells && told.2 == request)
            && !self.moved
        {
            return;
        }
        self.told = Some((state, shells.to_vec(), request.clone()));
        self.moved = false;
        (self.sink)(ActivityChange::Doing(Box::new(SessionActivity {
            session: self.session.0.to_string(),
            state,
            subagents: self.subagents.clone(),
            shells: shells.to_vec(),
            todos: todos.cloned(),
            mode,
            request,
            stall: self.first_stall(),
        })));
    }

    pub(crate) fn end(&self) {
        (self.sink)(ActivityChange::Ended {
            session: self.session.0.to_string(),
        });
    }
}

/// Blocked on the first request waiting on an answer, a permission request
/// before a question, else on a provider that has one of its conversations
/// `stalled`, else working while a turn, a subagent, or a shell runs, else
/// blocked on a finished plan that `plan_waits`, else idle.
pub(crate) fn session_state(
    waiting: impl IntoIterator<Item = BlockKind>,
    stalled: bool,
    busy: bool,
    plan_waits: bool,
) -> PaneState {
    let mut blocked = None;
    for kind in waiting {
        if kind == BlockKind::Permission {
            return PaneState::Blocked(Some(kind));
        }
        blocked = Some(kind);
    }
    match blocked {
        Some(kind) => PaneState::Blocked(Some(kind)),
        None if stalled => PaneState::Blocked(Some(BlockKind::Provider)),
        None if busy => PaneState::Working,
        None if plan_waits => PaneState::Blocked(Some(BlockKind::Plan)),
        None => PaneState::Idle,
    }
}

fn wall_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use caudra_terminal_host::status::StallCause;
    use test_case::test_case;

    use super::*;

    const SESSION: &str = "session";
    const EARLY: &str = "early";
    const LATE: &str = "late";
    const NAME: &str = "Review";

    #[test_case(&[], false, false, false, PaneState::Idle ; "idle")]
    #[test_case(&[], false, true, false, PaneState::Working ; "working")]
    #[test_case(&[BlockKind::Question], false, false, false, PaneState::Blocked(Some(BlockKind::Question)) ; "question_while_nothing_runs")]
    #[test_case(&[BlockKind::Permission], false, true, false, PaneState::Blocked(Some(BlockKind::Permission)) ; "permission_over_work")]
    #[test_case(&[BlockKind::Question, BlockKind::Permission], false, true, false, PaneState::Blocked(Some(BlockKind::Permission)) ; "permission_over_question")]
    #[test_case(&[BlockKind::Permission, BlockKind::Question], false, true, false, PaneState::Blocked(Some(BlockKind::Permission)) ; "permission_over_a_later_question")]
    #[test_case(&[BlockKind::Secret], false, true, false, PaneState::Blocked(Some(BlockKind::Secret)) ; "secret_over_work")]
    #[test_case(&[BlockKind::Secret, BlockKind::Permission], false, false, false, PaneState::Blocked(Some(BlockKind::Permission)) ; "permission_over_secret")]
    #[test_case(&[], false, false, true, PaneState::Blocked(Some(BlockKind::Plan)) ; "plan_while_nothing_runs")]
    #[test_case(&[], false, true, true, PaneState::Working ; "work_over_plan")]
    #[test_case(&[BlockKind::Question], false, false, true, PaneState::Blocked(Some(BlockKind::Question)) ; "question_over_plan")]
    #[test_case(&[], true, true, false, PaneState::Blocked(Some(BlockKind::Provider)) ; "provider_over_work")]
    #[test_case(&[], true, false, true, PaneState::Blocked(Some(BlockKind::Provider)) ; "provider_over_plan")]
    #[test_case(&[BlockKind::Question], true, true, false, PaneState::Blocked(Some(BlockKind::Question)) ; "question_over_provider")]
    fn a_session_is_blocked_over_working_over_idle(
        waiting: &[BlockKind],
        stalled: bool,
        busy: bool,
        plan_waits: bool,
        expected: PaneState,
    ) {
        assert_eq!(
            session_state(waiting.iter().copied(), stalled, busy, plan_waits),
            expected
        );
    }

    fn told_modes(told: &Mutex<Vec<ActivityChange>>) -> Vec<Option<bool>> {
        match told.lock().unwrap().last() {
            Some(ActivityChange::Doing(doing)) => doing
                .subagents
                .iter()
                .map(|subagent| subagent.background)
                .collect(),
            _ => Vec::new(),
        }
    }

    #[test]
    fn a_subagent_is_told_with_its_mode_once_the_runtime_lists_it() {
        let told = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&told);
        let mut activity = Activity::new(
            SessionId::from(SESSION),
            Arc::new(move |change| sink.lock().unwrap().push(change)),
        );

        activity.subagent_started(EARLY, NAME);
        activity.tell(PaneState::Working, &[], None, PaneMode::Build, None);
        assert_eq!(told_modes(&told), [None]);

        activity.subagent_modes(HashMap::from([
            (EARLY.to_owned(), true),
            (LATE.to_owned(), false),
        ]));
        activity.tell(PaneState::Working, &[], None, PaneMode::Build, None);
        assert_eq!(told_modes(&told), [Some(true)]);

        activity.subagent_started(LATE, NAME);
        activity.tell(PaneState::Working, &[], None, PaneMode::Build, None);
        assert_eq!(told_modes(&told), [Some(true), Some(false)]);
    }
    fn stall(provider: &str) -> ProviderStall {
        ProviderStall {
            provider: provider.to_owned(),
            model: String::new(),
            cause: StallCause::Spent,
            message: String::new(),
            until_ms: None,
        }
    }

    #[test_case(&[] => None ; "nothing")]
    #[test_case(&[(Some(LATE), true), (Some(EARLY), true)] => Some((EARLY.into(), 1)) ; "the_oldest_subagent")]
    #[test_case(&[(Some(EARLY), true), (None, true)] => Some((SESSION.into(), 1)) ; "the_main_agent_first")]
    #[test_case(&[(None, true), (Some(LATE), true), (None, false)] => Some((LATE.into(), 0)) ; "a_subagent_once_the_main_agent_goes_on")]
    #[test_case(&[(Some(EARLY), true), (Some(EARLY), false)] => None ; "recovered")]
    #[test_case(&[(Some(NAME), true)] => None ; "a_subagent_that_does_not_run")]
    fn the_first_stall_of_a_session_is_told(
        changes: &[(Option<&str>, bool)],
    ) -> Option<(String, usize)> {
        let mut activity = Activity::new(SessionId::from(SESSION), Arc::new(|_| {}));
        activity.subagent_started(EARLY, NAME);
        activity.subagent_started(LATE, NAME);
        for (subagent, stalls) in changes {
            let stall = stall(subagent.unwrap_or(SESSION));
            activity.stalled(*subagent, stalls.then_some(&stall));
        }
        let told = activity.first_stall();
        assert_eq!(activity.is_stalled(), told.is_some());
        assert!(told.as_ref().is_none_or(|told| {
            let named = told.subagent.as_ref().map(|subagent| subagent.id.as_str());
            named.unwrap_or(SESSION) == told.provider
        }));
        told.map(|told| (told.provider, told.more))
    }

    #[test]
    fn a_subagent_takes_its_stall_along_when_it_ends() {
        let mut activity = Activity::new(SessionId::from(SESSION), Arc::new(|_| {}));
        activity.subagent_started(EARLY, NAME);
        activity.stalled(Some(EARLY), Some(&stall(EARLY)));
        activity.subagent_ended(EARLY);
        assert!(!activity.is_stalled());
    }
}
