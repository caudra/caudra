use std::collections::{HashMap, HashSet};

use caudra_providers::{CaudraId, ContentBlock, ProviderEvent, StreamResponse};
use tracing::warn;

const MINTED_PREFIX: &str = "call_";

/// The ids a session's tool calls go by. Results, stored outputs, the changes
/// list and every client's cards key a call by its id across the whole
/// session, but a model can send none or reuse one from an earlier turn, as
/// some local OpenAI-compatible servers do. Such a call gets a fresh id before
/// anything sees it. Every other call keeps the id its provider gave it.
#[derive(Default)]
pub(crate) struct CallIds {
    taken: HashSet<String>,
    /// Per provider id, the id each call it named goes by, in arrival order.
    /// A retried attempt that sends the same calls gets the same ids, so the
    /// results speculative dispatch kept stay claimable.
    assigned: HashMap<String, Vec<String>>,
    /// Per provider id, how many calls the current attempt started under it.
    started: HashMap<String, usize>,
}

impl CallIds {
    pub(crate) fn new<'a>(taken: impl IntoIterator<Item = &'a str>) -> Self {
        Self {
            taken: taken.into_iter().map(str::to_owned).collect(),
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
        let id = if raw.is_empty() || self.taken.contains(raw) {
            let minted = format!("{MINTED_PREFIX}{}", CaudraId::generate());
            warn!(provider_id = raw, id = %minted, "tool call id empty or already used; minted a fresh one");
            minted
        } else {
            raw.to_owned()
        };
        self.taken.insert(id.clone());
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

    const EARLIER: &str = "call_0";
    const TRUNCATED_INPUT: &str = "{";
    const FRESH: &str = "toolu_fresh";
    const EMPTY: &str = "";
    const TOOL: &str = "file_write";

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

    #[test_case(&[], FRESH, true ; "a_new_id_is_kept")]
    #[test_case(&[EARLIER], EARLIER, false ; "an_id_an_earlier_turn_used_is_replaced")]
    #[test_case(&[], EMPTY, false ; "an_empty_id_is_replaced")]
    fn a_call_keeps_its_id_only_when_it_is_new(history: &[&str], raw: &str, kept: bool) {
        let mut ids = CallIds::new(history.iter().copied());
        let (streamed, response) = stream(&mut ids, &[raw]);
        let stored = call_ids(&response);
        assert_eq!(stored, [streamed[0].as_str()]);
        assert_eq!(stored[0] == raw, kept);
        assert!(!stored[0].is_empty());
        assert!(!history.contains(&stored[0]));
    }

    #[test]
    fn a_repeated_id_across_turns_goes_by_distinct_ids() {
        let mut ids = CallIds::new([]);
        let (_, first) = stream(&mut ids, &[EARLIER]);
        let mut next = CallIds::new(call_ids(&first));
        let (_, second) = stream(&mut next, &[EARLIER]);
        assert_eq!(call_ids(&first), [EARLIER]);
        assert_ne!(call_ids(&second), [EARLIER]);
    }

    #[test]
    fn calls_sharing_an_id_in_one_response_go_by_distinct_ids() {
        let mut ids = CallIds::new([]);
        let (_, response) = stream(&mut ids, &[EMPTY, EMPTY]);
        let stored = call_ids(&response);
        assert_ne!(stored[0], stored[1]);
    }

    #[test]
    fn a_retried_attempt_keeps_the_ids_the_first_one_streamed() {
        let mut ids = CallIds::new([EARLIER]);
        let (first, _) = stream(&mut ids, &[EARLIER]);
        let (retried, response) = stream(&mut ids, &[EARLIER]);
        assert_eq!(first, retried);
        assert_eq!(call_ids(&response), [first[0].as_str()]);
    }

    #[test]
    fn an_invalid_input_follows_its_renamed_call() {
        let mut ids = CallIds::new([EARLIER]);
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
