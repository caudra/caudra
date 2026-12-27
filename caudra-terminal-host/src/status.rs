use std::borrow::Cow;

use serde::{Deserialize, Serialize};

/// What a pane shows about the agent in it. `Done` and `Error` are outcomes
/// the user has not acknowledged yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaneState {
    Idle,
    Working,
    Blocked(Option<BlockKind>),
    Done,
    Error,
}

/// The mode the agent in a pane works in: building, or planning, where it
/// writes only its plan.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaneMode {
    #[default]
    Build,
    Plan,
}

/// Why the model's answer takes unusually long.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RequestDelay {
    /// The provider sent nothing for longer than it usually takes.
    Slow { provider: String },
    /// The request failed and waits to be sent again.
    Retrying,
}

/// Why requests to a provider get nowhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StallCause {
    /// No account the conversation may use has quota left.
    Spent,
    /// Every attempt failed for a while: an outage, a rate limit or a lost connection.
    Failing,
}

/// The stalled conversation of a session that the user hears of first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionStall {
    /// The provider as the user knows it, such as `Anthropic`.
    pub provider: String,
    pub cause: StallCause,
    /// When quota comes back, in Unix milliseconds, where the provider said so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_ms: Option<u64>,
    /// The subagent that is stuck, when it is not the main agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<StalledSubagent>,
    /// How many more conversations of the session are stuck.
    #[serde(default)]
    pub more: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StalledSubagent {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockKind {
    Permission,
    Question,
    Auth,
    /// A finished plan waits for the user to implement or refine it.
    Plan,
    /// The agent's `request_secret` card waits for a token, key or password.
    Secret,
    /// A model provider gives a conversation no answers, so it waits until the provider recovers or
    /// the user moves it to another model.
    Provider,
}

impl PaneState {
    fn priority(self) -> u8 {
        match self {
            Self::Idle => 0,
            Self::Done => 1,
            Self::Error => 2,
            Self::Working => 3,
            Self::Blocked(_) => 4,
        }
    }

    pub fn is_blocked(self) -> bool {
        matches!(self, Self::Blocked(_))
    }
}

/// The persistent status a pane reports. Only a blocked pane has a label,
/// which names what waits for the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneStatus {
    pub state: PaneState,
    pub label: Option<Cow<'static, str>>,
    /// What brings the agent back once the host restores the pane.
    pub resume: Option<Vec<String>>,
}

impl PaneStatus {
    pub const fn new(state: PaneState) -> Self {
        Self {
            state,
            label: None,
            resume: None,
        }
    }
}

/// What a host shows for the pane besides its state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneMetadata<'a> {
    pub title: Cow<'a, str>,
    pub model: Cow<'a, str>,
    pub context_percent: Option<u32>,
    /// The id `caudra --resume` reopens the session by, while there is a
    /// saved session to reopen.
    pub session_id: Option<Cow<'a, str>>,
    /// The subagents still running in the session, oldest first.
    pub subagents: Vec<PaneSubagent>,
}

/// A subagent a host may list under the pane that runs it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneSubagent {
    /// The task id `caudra.task` addresses it by.
    pub id: String,
    pub name: String,
    /// Unix milliseconds, 0 when unknown.
    pub started_at_ms: u64,
    /// Whether it runs in the background rather than holding up the turn
    /// that started it, `None` where whoever tells it does not know.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background: Option<bool>,
}

/// A shell command a session runs, by the tool call that started it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneShell {
    pub call_id: String,
    /// The subagent whose conversation holds the call, when it is not the
    /// session's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<String>,
    /// The background task that runs it, when it runs as one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// Unix milliseconds, 0 when unknown, as from a node that predates it.
    #[serde(default)]
    pub started_at_ms: u64,
}

impl PaneMetadata<'_> {
    pub fn into_owned(self) -> PaneMetadata<'static> {
        PaneMetadata {
            title: Cow::Owned(self.title.into_owned()),
            model: Cow::Owned(self.model.into_owned()),
            context_percent: self.context_percent,
            session_id: self
                .session_id
                .map(|session_id| Cow::Owned(session_id.into_owned())),
            subagents: self.subagents,
        }
    }
}

/// One status for several sessions in one pane: blocked over working over an
/// error over a completion over idle, the first of a kind winning.
pub fn aggregate(statuses: impl IntoIterator<Item = PaneStatus>) -> PaneStatus {
    statuses
        .into_iter()
        .fold(PaneStatus::new(PaneState::Idle), |selected, candidate| {
            if candidate.state.priority() > selected.state.priority() {
                candidate
            } else {
                selected
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_case::test_case;

    const BLOCKER: &str = "Permission requested: shell";
    const OTHER_BLOCKER: &str = "Question requested";
    const CALL_ID: &str = "call-1";
    const SUBAGENT_ID: &str = "task-1";
    const SUBAGENT_NAME: &str = "Review";
    const STARTED_AT_MS: u64 = 7;

    fn blocked(label: &'static str) -> PaneStatus {
        PaneStatus {
            label: Some(label.into()),
            ..PaneStatus::new(PaneState::Blocked(Some(BlockKind::Permission)))
        }
    }

    #[test_case(PaneState::Idle, PaneState::Done, PaneState::Done ; "done_over_idle")]
    #[test_case(PaneState::Done, PaneState::Error, PaneState::Error ; "error_over_done")]
    #[test_case(PaneState::Error, PaneState::Working, PaneState::Working ; "work_over_error")]
    #[test_case(PaneState::Working, PaneState::Blocked(None), PaneState::Blocked(None) ; "blocked_over_work")]
    fn aggregate_orders_states(first: PaneState, second: PaneState, expected: PaneState) {
        for order in [[first, second], [second, first]] {
            assert_eq!(
                aggregate(order.map(PaneStatus::new)).state,
                expected,
                "{order:?}"
            );
        }
    }

    #[test]
    fn the_first_blocked_session_names_the_pane() {
        assert_eq!(
            aggregate([
                PaneStatus::new(PaneState::Working),
                blocked(BLOCKER),
                blocked(OTHER_BLOCKER)
            ]),
            blocked(BLOCKER)
        );
    }

    #[test]
    fn no_sessions_is_idle() {
        assert_eq!(aggregate([]), PaneStatus::new(PaneState::Idle));
    }

    #[test]
    fn a_shell_from_an_older_peer_reads_with_no_start_time() {
        let shell: PaneShell = serde_json::from_value(serde_json::json!({ "call_id": CALL_ID }))
            .expect("an older peer's shell reads");

        assert_eq!(
            shell,
            PaneShell {
                call_id: CALL_ID.into(),
                subagent: None,
                task: None,
                started_at_ms: 0,
            }
        );
    }

    #[test]
    fn a_subagent_from_an_older_peer_reads_with_no_mode() {
        let subagent: PaneSubagent = serde_json::from_value(serde_json::json!({
            "id": SUBAGENT_ID,
            "name": SUBAGENT_NAME,
            "started_at_ms": STARTED_AT_MS,
        }))
        .expect("an older peer's subagent reads");

        assert_eq!(subagent.background, None);
    }
}
