use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use caudra_providers::{ContentBlock, HistoryItemKind, ProviderEvent, StreamResponse};
use caudra_storage::id::CallId;
use tracing::warn;

use crate::stored_session::StoredSession;

/// Every call id a session tree went by: its main agent's, its subagents' and
/// its background tasks'. One map stores all their outputs, so a child must
/// never go by an id its parent or a sibling went by, though each one's
/// provider numbers its calls alone, as some local OpenAI-compatible servers
/// do (`call_0` for every conversation's first call). Shared like the path
/// locks.
#[derive(Default)]
pub struct SessionCallIds(Mutex<HashSet<String>>);

impl SessionCallIds {
    /// The ids `session`'s record went by: every stored output's, and every
    /// call its conversations and its subagents' hold.
    pub(crate) fn stored(session: &StoredSession) -> Arc<Self> {
        let subagents = session
            .subagent_messages()
            .values()
            .flat_map(|items| items.iter());
        let calls = session
            .messages()
            .iter()
            .chain(subagents)
            .filter_map(|item| match &item.kind {
                HistoryItemKind::ToolCall { call_id, .. } => Some(call_id),
                _ => None,
            });
        let ids = session
            .tool_outputs()
            .keys()
            .chain(calls)
            .cloned()
            .collect();
        Arc::new(Self(Mutex::new(ids)))
    }

    fn take<'a>(&self, taken: impl IntoIterator<Item = &'a str>) {
        let mut ids = self.ids();
        for id in taken {
            if !ids.contains(id) {
                ids.insert(id.to_owned());
            }
        }
    }

    /// `raw` unless it is empty or the session went by it already, else a
    /// fresh id. The session goes by the answer from then on.
    fn claim(&self, raw: &str) -> String {
        let mut ids = self.ids();
        if !raw.is_empty() && !ids.contains(raw) {
            ids.insert(raw.to_owned());
            return raw.to_owned();
        }
        let minted = CallId::generate().to_string();
        warn!(provider_id = raw, id = %minted, "tool call id empty or already used; minted a fresh one");
        ids.insert(minted.clone());
        minted
    }

    fn ids(&self) -> MutexGuard<'_, HashSet<String>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The ids one agent's tool calls go by. Results, stored outputs, the changes
/// list and every client's cards key a call by its id across the whole
/// session tree, but a model can send none or reuse one from an earlier turn
/// or another conversation. Such a call gets a fresh id before anything sees
/// it. Every other call keeps the id its provider gave it.
#[derive(Default)]
pub(crate) struct CallIds {
    session: Arc<SessionCallIds>,
    /// Per provider id, the id each call it named goes by, in arrival order.
    /// A retried attempt that sends the same calls gets the same ids, so the
    /// results speculative dispatch kept stay claimable.
    assigned: HashMap<String, Vec<String>>,
    /// Per provider id, how many calls the current attempt started under it.
    started: HashMap<String, usize>,
}

impl CallIds {
    /// The ids of an agent of `session` whose own history went by `taken`,
    /// which the session holds from then on.
    pub(crate) fn new<'a>(
        taken: impl IntoIterator<Item = &'a str>,
        session: &Arc<SessionCallIds>,
    ) -> Self {
        session.take(taken);
        Self {
            session: Arc::clone(session),
            ..Self::default()
        }
    }

    pub(super) fn begin_attempt(&mut self) {
        self.started.clear();
    }

    pub(super) fn translate(&mut self, event: &mut ProviderEvent) {
        match event {
            ProviderEvent::ToolUseStart { id, .. } => *id = self.start(id),
            ProviderEvent::ToolInputDelta { id, .. } => {
                if let Some(own) = self.current(id) {
                    *id = own;
                }
            }
            ProviderEvent::ToolInputReady { id, .. } => {
                *id = match self.current(id) {
                    Some(own) => own,
                    None => self.start(id),
                };
            }
            _ => {}
        }
    }

    /// Gives the response's calls the ids their streamed events went by.
    pub(super) fn rename(&mut self, response: &mut StreamResponse) {
        let mut seen: HashMap<String, usize> = HashMap::new();
        for block in &mut response.message.content {
            let ContentBlock::ToolUse { id, .. } = block else {
                continue;
            };
            let count = seen.entry(id.clone()).or_default();
            let nth = *count;
            *count += 1;
            let own = self.nth(id, nth);
            if own == *id {
                continue;
            }
            if nth == 0
                && let Some(invalid) = response.invalid_tool_inputs.remove(id.as_str())
            {
                response.invalid_tool_inputs.insert(own.clone(), invalid);
            }
            *id = own;
        }
    }

    fn start(&mut self, raw: &str) -> String {
        let count = self.started.entry(raw.to_owned()).or_default();
        let nth = *count;
        *count += 1;
        self.nth(raw, nth)
    }

    fn current(&self, raw: &str) -> Option<String> {
        let started = *self.started.get(raw)?;
        self.assigned.get(raw)?.get(started - 1).cloned()
    }

    /// The id of the `nth` call the provider named `raw`.
    fn nth(&mut self, raw: &str, nth: usize) -> String {
        let ids = self.assigned.entry(raw.to_owned()).or_default();
        if let Some(id) = ids.get(nth) {
            return id.clone();
        }
        let id = self.session.claim(raw);
        ids.push(id.clone());
        id
    }
}

#[cfg(test)]
mod tests {
    use caudra_providers::{InvalidToolInput, Message, Role};
    use serde_json::json;
    use test_case::test_case;

    use super::*;
    use crate::{History, ToolOutput};

    const EARLIER: &str = "call_0";
    const TRUNCATED_INPUT: &str = "{";
    const FRESH: &str = "toolu_fresh";
    const EMPTY: &str = "";
    const TOOL: &str = "file_write";
    const OUTPUT: &str = "written";
    const TASK: &str = "tsk_earlier";
    const MODEL_SPEC: &str = "anthropic/claude-sonnet-4-5";
    const CWD: &str = "/work/project";

    fn start(id: &str) -> ProviderEvent {
        ProviderEvent::ToolUseStart {
            id: id.into(),
            name: TOOL.into(),
            source_ordinal: None,
        }
    }

    fn delta(id: &str) -> ProviderEvent {
        ProviderEvent::ToolInputDelta {
            id: id.into(),
            delta: "{}".into(),
        }
    }

    fn event_id(event: &ProviderEvent) -> &str {
        match event {
            ProviderEvent::ToolUseStart { id, .. }
            | ProviderEvent::ToolInputDelta { id, .. }
            | ProviderEvent::ToolInputReady { id, .. } => id,
            _ => unreachable!("only call events carry an id"),
        }
    }

    fn response(ids: &[&str]) -> StreamResponse {
        StreamResponse {
            message: Message {
                role: Role::Assistant,
                content: ids
                    .iter()
                    .map(|id| ContentBlock::tool_use(*id, TOOL, json!({})))
                    .collect(),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn call_ids(response: &StreamResponse) -> Vec<&str> {
        response.message.tool_uses().map(|(id, _, _)| id).collect()
    }

    /// Streams one attempt's calls through `ids` and returns the ids each
    /// call's events and its final block went by.
    fn stream(ids: &mut CallIds, raws: &[&str]) -> (Vec<String>, StreamResponse) {
        ids.begin_attempt();
        let mut streamed = Vec::new();
        for raw in raws {
            let mut announced = start(raw);
            ids.translate(&mut announced);
            let mut fragment = delta(raw);
            ids.translate(&mut fragment);
            assert_eq!(event_id(&announced), event_id(&fragment));
            streamed.push(event_id(&announced).to_owned());
        }
        let mut response = response(raws);
        ids.rename(&mut response);
        (streamed, response)
    }

    /// The ids of an agent alone in its session, whose history went by `history`.
    fn alone<'a>(history: impl IntoIterator<Item = &'a str>) -> CallIds {
        CallIds::new(history, &Arc::default())
    }

    /// Where a stored session's record went by an id.
    enum Record {
        Output,
        Conversation,
        Subagent,
    }

    fn recorded(record: Record) -> StoredSession {
        let mut session = StoredSession::new(MODEL_SPEC, CWD);
        let call = History::new(vec![response(&[EARLIER]).message]).into_items();
        match record {
            Record::Output => {
                session.insert_tool_output(EARLIER.into(), ToolOutput::Plain(OUTPUT.into()));
            }
            Record::Conversation => call.into_iter().for_each(|item| session.push_message(item)),
            Record::Subagent => session.set_subagent_history(TASK.into(), call, None),
        }
        session
    }

    #[test_case(&[], FRESH, true ; "a_new_id_is_kept")]
    #[test_case(&[EARLIER], EARLIER, false ; "an_id_an_earlier_turn_used_is_replaced")]
    #[test_case(&[], EMPTY, false ; "an_empty_id_is_replaced")]
    fn a_call_keeps_its_id_only_when_it_is_new(history: &[&str], raw: &str, kept: bool) {
        let mut ids = alone(history.iter().copied());
        let (streamed, response) = stream(&mut ids, &[raw]);
        let stored = call_ids(&response);
        assert_eq!(stored, [streamed[0].as_str()]);
        assert_eq!(stored[0] == raw, kept);
        assert!(!stored[0].is_empty());
        assert!(!history.contains(&stored[0]));
    }

    #[test]
    fn a_repeated_id_across_turns_goes_by_distinct_ids() {
        let mut ids = alone([]);
        let (_, first) = stream(&mut ids, &[EARLIER]);
        let mut next = alone(call_ids(&first));
        let (_, second) = stream(&mut next, &[EARLIER]);
        assert_eq!(call_ids(&first), [EARLIER]);
        assert_ne!(call_ids(&second), [EARLIER]);
    }

    /// A parent, its child and the child's sibling, whose providers each
    /// number their calls from `call_0`.
    #[test]
    fn agents_of_one_session_never_go_by_one_id() {
        let session = Arc::default();
        let responses: Vec<_> = (0..3)
            .map(|_| stream(&mut CallIds::new([], &session), &[EARLIER]).1)
            .collect();
        let ids: HashSet<_> = responses.iter().flat_map(call_ids).collect();
        assert_eq!(call_ids(&responses[0]), [EARLIER]);
        assert_eq!(ids.len(), responses.len());
    }

    #[test_case(Record::Output ; "a_stored_output")]
    #[test_case(Record::Conversation ; "a_call_of_its_conversation")]
    #[test_case(Record::Subagent ; "a_call_of_a_subagent")]
    fn an_id_the_stored_session_went_by_is_replaced(record: Record) {
        let session = SessionCallIds::stored(&recorded(record));
        let (_, response) = stream(&mut CallIds::new([], &session), &[EARLIER]);
        assert_ne!(call_ids(&response), [EARLIER]);
    }

    #[test]
    fn calls_sharing_an_id_in_one_response_go_by_distinct_ids() {
        let mut ids = alone([]);
        let (_, response) = stream(&mut ids, &[EMPTY, EMPTY]);
        let stored = call_ids(&response);
        assert_ne!(stored[0], stored[1]);
    }

    #[test_case(&[EARLIER] ; "an_id_it_minted")]
    #[test_case(&[] ; "an_id_the_session_took_from_its_first_attempt")]
    fn a_retried_attempt_keeps_the_ids_the_first_one_streamed(history: &[&str]) {
        let mut ids = alone(history.iter().copied());
        let (first, _) = stream(&mut ids, &[EARLIER]);
        let (retried, response) = stream(&mut ids, &[EARLIER]);
        assert_eq!(first, retried);
        assert_eq!(call_ids(&response), [first[0].as_str()]);
    }

    #[test]
    fn an_invalid_input_follows_its_renamed_call() {
        let mut ids = alone([EARLIER]);
        let mut response = response(&[EARLIER]);
        response.invalid_tool_inputs.insert(
            EARLIER.into(),
            InvalidToolInput {
                raw: TRUNCATED_INPUT.into(),
                complete: false,
                clipped: false,
            },
        );
        ids.rename(&mut response);
        let renamed = call_ids(&response)[0].to_owned();
        assert_eq!(
            response.invalid_tool_inputs.keys().collect::<Vec<_>>(),
            [&renamed]
        );
    }
}
