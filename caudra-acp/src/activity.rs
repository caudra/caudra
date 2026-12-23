//! What each session a shared host runs is doing, told to whoever shows it:
//! a turn running, a question or permission request waiting on an answer,
//! the subagents still running, the main agent's todo list, and whether it
//! plans or builds.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use agent_client_protocol_schema::v1::SessionId;
use caudra_link::todos::TodoSummary;
use caudra_terminal_host::status::{
    BlockKind, PaneMode, PaneShell, PaneState, PaneSubagent, RequestDelay,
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
}

/// What a sink hears of one session: what it does each time that changes,
/// then that it ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActivityChange {
    Doing(SessionActivity),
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
    /// Whether each agent task the session's runtime lists runs in the
    /// background, by task id.
    modes: HashMap<String, bool>,
    told: Option<(PaneState, Vec<PaneShell>, Option<RequestDelay>)>,
    /// Whether a subagent started or ended, or the todo list or the mode
    /// changed, since the sink was last told.
    moved: bool,
}

impl Activity {
    pub(crate) fn new(session: SessionId, sink: ActivitySink) -> Self {
        Self {
            session,
            sink,
            subagents: Vec::new(),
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
        (self.sink)(ActivityChange::Doing(SessionActivity {
            session: self.session.0.to_string(),
            state,
            subagents: self.subagents.clone(),
            shells: shells.to_vec(),
            todos: todos.cloned(),
            mode,
            request,
        }));
    }

    pub(crate) fn end(&self) {
        (self.sink)(ActivityChange::Ended {
            session: self.session.0.to_string(),
        });
    }
}

/// Blocked on the first request waiting on an answer, a permission request
/// before a question, else working while a turn, a subagent, or a shell
/// runs, else blocked on a finished plan that `plan_waits`, else idle.
pub(crate) fn session_state(
    waiting: impl IntoIterator<Item = BlockKind>,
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

    use test_case::test_case;

    use super::*;

    const SESSION: &str = "session";
    const EARLY: &str = "early";
    const LATE: &str = "late";
    const NAME: &str = "Review";

    #[test_case(&[], false, false, PaneState::Idle ; "idle")]
    #[test_case(&[], true, false, PaneState::Working ; "working")]
    #[test_case(&[BlockKind::Question], false, false, PaneState::Blocked(Some(BlockKind::Question)) ; "question_while_nothing_runs")]
    #[test_case(&[BlockKind::Permission], true, false, PaneState::Blocked(Some(BlockKind::Permission)) ; "permission_over_work")]
    #[test_case(&[BlockKind::Question, BlockKind::Permission], true, false, PaneState::Blocked(Some(BlockKind::Permission)) ; "permission_over_question")]
    #[test_case(&[BlockKind::Permission, BlockKind::Question], true, false, PaneState::Blocked(Some(BlockKind::Permission)) ; "permission_over_a_later_question")]
    #[test_case(&[BlockKind::Secret], true, false, PaneState::Blocked(Some(BlockKind::Secret)) ; "secret_over_work")]
    #[test_case(&[BlockKind::Secret, BlockKind::Permission], false, false, PaneState::Blocked(Some(BlockKind::Permission)) ; "permission_over_secret")]
    #[test_case(&[], false, true, PaneState::Blocked(Some(BlockKind::Plan)) ; "plan_while_nothing_runs")]
    #[test_case(&[], true, true, PaneState::Working ; "work_over_plan")]
    #[test_case(&[BlockKind::Question], false, true, PaneState::Blocked(Some(BlockKind::Question)) ; "question_over_plan")]
    fn a_session_is_blocked_over_working_over_idle(
        waiting: &[BlockKind],
        busy: bool,
        plan_waits: bool,
        expected: PaneState,
    ) {
        assert_eq!(
            session_state(waiting.iter().copied(), busy, plan_waits),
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
}
