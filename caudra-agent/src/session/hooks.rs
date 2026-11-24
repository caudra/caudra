use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use caudra_storage::id::SessionId;
use serde_json::{Value, json};

use crate::types::LEARNING_EVENT_RUN_ID;
use crate::{AgentEvent, Envelope};

pub const TURN_START: &str = "TurnStart";
pub const TURN_END: &str = "TurnEnd";
pub const TURN_ERROR: &str = "TurnError";
pub const TOOL_START: &str = "ToolStart";
pub const TOOL_DONE: &str = "ToolDone";

const SESSION_ID_FIELD: &str = "session_id";

/// What hears a session's turns and tool calls wherever the session runs, such as plugin
/// autocmds.
pub trait SessionHooks: Send + Sync {
    /// Hears `event` with `data`, whose handlers resolve paths in `dir`, or in the process
    /// directory without one. It must never block, since the session fires it as it publishes.
    fn fire(&self, event: &str, data: Value, dir: Option<PathBuf>);
}

/// Fires a session's hooks from the events it publishes: every tool start and finish, and the
/// end of each run once, by whichever of its `Done` or `Error` comes first.
pub(crate) struct HookRelay {
    hooks: Arc<dyn SessionHooks>,
    session_id: String,
    dir: Box<dyn Fn() -> Option<PathBuf> + Send + Sync>,
    /// One past the last run whose end fired.
    ended: AtomicU64,
}

impl HookRelay {
    pub(crate) fn new(
        hooks: Arc<dyn SessionHooks>,
        session_id: SessionId,
        dir: impl Fn() -> Option<PathBuf> + Send + Sync + 'static,
    ) -> Self {
        Self {
            hooks,
            session_id: session_id.to_string(),
            dir: Box::new(dir),
            ended: AtomicU64::new(0),
        }
    }

    pub(crate) fn turn_started(&self) {
        self.fire(TURN_START, json!({}));
    }

    pub(crate) fn observe(&self, envelope: &Envelope) {
        match &envelope.event {
            AgentEvent::ToolStart(start) => self.fire(
                TOOL_START,
                json!({ "tool_id": start.id, "tool": start.tool }),
            ),
            AgentEvent::ToolDone(done) => {
                self.fire(TOOL_DONE, json!({ "tool_id": done.id, "tool": done.tool }));
            }
            AgentEvent::Done { .. } if self.ends_run(envelope) => self.fire(TURN_END, json!({})),
            AgentEvent::Error { message } if self.ends_run(envelope) => {
                self.fire(TURN_ERROR, json!({ "message": message }));
            }
            _ => {}
        }
    }

    fn ends_run(&self, envelope: &Envelope) -> bool {
        let main_run = envelope.subagent.is_none()
            && envelope.task.is_none()
            && envelope.workflow.is_none()
            && envelope.run_id < LEARNING_EVENT_RUN_ID;
        main_run && self.ended.fetch_max(envelope.run_id + 1, Ordering::Relaxed) <= envelope.run_id
    }

    fn fire(&self, event: &str, mut data: Value) {
        if let Some(fields) = data.as_object_mut() {
            fields.insert(SESSION_ID_FIELD.into(), self.session_id.clone().into());
        }
        self.hooks.fire(event, data, (self.dir)());
    }
}

/// Hooks that keep what they heard, in order.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct RecordingHooks(std::sync::Mutex<Vec<(String, Value, Option<PathBuf>)>>);

#[cfg(test)]
impl RecordingHooks {
    pub(crate) fn events(&self) -> Vec<String> {
        self.heard().into_iter().map(|(event, ..)| event).collect()
    }

    pub(crate) fn heard(&self) -> Vec<(String, Value, Option<PathBuf>)> {
        self.0.lock().unwrap().clone()
    }
}

#[cfg(test)]
impl SessionHooks for RecordingHooks {
    fn fire(&self, event: &str, data: Value, dir: Option<PathBuf>) {
        self.0.lock().unwrap().push((event.into(), data, dir));
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;
    use crate::DoneReason;
    use crate::types::{BACKGROUND_EVENT_RUN_ID, SubagentInfo};

    const ERROR_MESSAGE: &str = "the provider refused";
    const SUBAGENT_TASK: &str = "child";

    fn envelope(event: AgentEvent, run_id: u64) -> Envelope {
        Envelope {
            event,
            subagent: None,
            run_id,
            task: None,
            workflow: None,
        }
    }

    fn done() -> AgentEvent {
        AgentEvent::Done {
            usage: Default::default(),
            num_turns: 1,
            reason: DoneReason::EndTurn,
        }
    }

    fn error() -> AgentEvent {
        AgentEvent::Error {
            message: ERROR_MESSAGE.into(),
        }
    }

    fn relay(hooks: &Arc<RecordingHooks>) -> HookRelay {
        HookRelay::new(
            Arc::clone(hooks) as Arc<dyn SessionHooks>,
            SessionId::generate(),
            || None,
        )
    }

    #[test_case(vec![done(), error()], &[TURN_END] ; "done_then_a_save_error")]
    #[test_case(vec![error(), done()], &[TURN_ERROR] ; "error_then_the_held_done")]
    fn a_run_ends_once_by_what_comes_first(events: Vec<AgentEvent>, heard: &[&str]) {
        let hooks = Arc::new(RecordingHooks::default());
        let relay = relay(&hooks);

        for event in events {
            relay.observe(&envelope(event, 1));
        }

        assert_eq!(hooks.events(), heard);
    }

    #[test]
    fn each_run_ends_on_its_own() {
        let hooks = Arc::new(RecordingHooks::default());
        let relay = relay(&hooks);

        relay.observe(&envelope(error(), 1));
        relay.observe(&envelope(done(), 2));
        relay.observe(&envelope(done(), 1));

        assert_eq!(hooks.events(), [TURN_ERROR, TURN_END]);
    }

    #[test]
    fn work_beside_the_run_never_ends_it() {
        let hooks = Arc::new(RecordingHooks::default());
        let relay = relay(&hooks);
        let mut subagent = envelope(done(), 1);
        subagent.subagent = Some(SubagentInfo {
            parent_tool_use_id: SUBAGENT_TASK.into(),
            task_id: SUBAGENT_TASK.into(),
            name: SUBAGENT_TASK.into(),
            prompt: None,
            model: None,
            thinking: None,
            fast: false,
            steer_tx: None,
            control: None,
        });

        relay.observe(&subagent);
        relay.observe(&envelope(done(), BACKGROUND_EVENT_RUN_ID));

        assert!(hooks.events().is_empty());
    }

    #[test]
    fn every_hook_names_the_session_and_its_directory() {
        let hooks = Arc::new(RecordingHooks::default());
        let session = SessionId::generate();
        let dir = PathBuf::from(SUBAGENT_TASK);
        let relay = HookRelay::new(Arc::clone(&hooks) as Arc<dyn SessionHooks>, session, {
            let dir = dir.clone();
            move || Some(dir.clone())
        });

        relay.turn_started();
        relay.observe(&envelope(error(), 1));

        let heard = hooks.heard();
        assert_eq!(
            heard,
            [
                (
                    TURN_START.to_owned(),
                    json!({ SESSION_ID_FIELD: session.to_string() }),
                    Some(dir.clone()),
                ),
                (
                    TURN_ERROR.to_owned(),
                    json!({ SESSION_ID_FIELD: session.to_string(), "message": ERROR_MESSAGE }),
                    Some(dir),
                ),
            ]
        );
    }
}
