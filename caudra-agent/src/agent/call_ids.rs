use std::collections::{HashMap, HashSet};
use std::iter;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_lock::OnceCell;
use caudra_providers::{ContentBlock, HistoryItemKind, ProviderEvent, StreamResponse};
use caudra_storage::StateDir;
use caudra_storage::id::{CallId, SessionId};
use caudra_storage::sessions::{SessionDatabase, SessionError, StreamFacts};
use flume::Receiver;
use serde::Deserialize;
use tracing::warn;

use crate::session_fork::{StreamEdges, UnreadEdges};
use crate::stored_session::StoredSession;

/// The `type` tags of the history items that carry a call id.
const CALL_ITEM_TYPES: [&str; 2] = ["tool_call", "tool_result"];
const SCAN_FAILED: &str = "could not read the call ids of the subagent histories the session left unread; minting fresh ones";

type Scan = Receiver<Result<HashSet<String>, SessionError>>;

/// Every call id a session tree went by: its main agent's, its subagents' and
/// its background tasks'. One map stores all their outputs, so a child must
/// never go by an id its parent or a sibling went by, though each one's
/// provider numbers its calls alone, as some local OpenAI-compatible servers
/// do (`call_0` for every conversation's first call). Shared like the path
/// locks.
pub struct SessionCallIds {
    ids: Mutex<HashSet<String>>,
    /// The read of the calls in the subagent histories the session's load
    /// left unread, until [`Self::scanned`] takes it in.
    scan: Mutex<Option<Scan>>,
    /// Set once `ids` holds every id the record went by, or the read of them
    /// failed: whether a provider's id may be kept.
    complete: OnceCell<bool>,
}

impl Default for SessionCallIds {
    fn default() -> Self {
        Self {
            ids: Mutex::default(),
            scan: Mutex::default(),
            complete: OnceCell::from(true),
        }
    }
}

/// The call ids of the unread subagent streams a load projected or found
/// stored facts of, so no scan reads those streams again.
#[derive(Debug, Default)]
pub(crate) struct ProjectedCallIds {
    streams: HashSet<String>,
    ids: HashSet<String>,
}

impl ProjectedCallIds {
    pub(crate) fn of(unread: &UnreadEdges, facts: &HashMap<String, StreamFacts>) -> Self {
        Self {
            streams: unread.keys().chain(facts.keys()).cloned().collect(),
            ids: unread
                .values()
                .flat_map(StreamEdges::call_ids)
                .chain(facts.values().flat_map(StreamFacts::call_ids))
                .cloned()
                .collect(),
        }
    }
}

/// The part of a stored history item that names a call.
#[derive(Deserialize)]
struct CallRef {
    #[serde(rename = "type")]
    kind: String,
    call_id: Option<String>,
}

impl SessionCallIds {
    /// The ids `session`'s record went by: every stored output's, those this
    /// build cannot read among them, every call and result its conversations
    /// hold, every subagent history's, the calls each subagent ran under, the
    /// subagents whose unsent messages it keeps, and every call that ran
    /// without a change record. The calls of the subagent histories the
    /// session holds unread come from `projected`, or are read from the
    /// record in `dir` meanwhile when its load projected none.
    pub(crate) fn stored(
        session: &StoredSession,
        dir: &StateDir,
        projected: &ProjectedCallIds,
    ) -> Arc<Self> {
        let histories = session.subagent_messages();
        let calls = session
            .messages()
            .iter()
            .chain(histories.values().flat_map(|items| items.iter()))
            .filter_map(|item| match &item.kind {
                HistoryItemKind::ToolCall { call_id, .. }
                | HistoryItemKind::ToolResult { call_id, .. } => Some(call_id),
                _ => None,
            });
        let subagents = session.subagents().iter().flat_map(|subagent| {
            iter::once(&subagent.tool_use_id)
                .chain(&subagent.parent_tool_use_id)
                .chain(&subagent.root_tool_use_id)
        });
        let unrecorded = session.meta.unrecorded.iter().map(|gap| &gap.call_id);
        let ids = session
            .tool_output_ids()
            .chain(session.unreadable_tool_outputs())
            .chain(session.meta.unsent_subagent_messages.keys())
            .chain(session.subagent_stream_ids())
            .chain(subagents)
            .chain(unrecorded)
            .chain(calls)
            .chain(&projected.ids)
            .cloned()
            .collect();
        let unread: Vec<String> = session
            .deferred_streams()
            .filter(|stream| !projected.streams.contains(*stream))
            .cloned()
            .collect();
        if unread.is_empty() {
            return Arc::new(Self {
                ids: Mutex::new(ids),
                ..Self::default()
            });
        }
        let (sender, receiver) = flume::bounded(1);
        let (dir, id) = (dir.clone(), session.id);
        smol::unblock(move || {
            let _ = sender.send(unread_call_ids(&dir, id, &unread));
        })
        .detach();
        Arc::new(Self {
            ids: Mutex::new(ids),
            scan: Mutex::new(Some(receiver)),
            complete: OnceCell::new(),
        })
    }

    /// Waits until the session holds the ids of the subagent histories its
    /// load left unread. A provider's id claimed before keeps none of its own.
    pub(crate) async fn scanned(&self) {
        self.complete
            .get_or_init(|| async {
                let scan = self
                    .scan
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take();
                let Some(scan) = scan else {
                    return true;
                };
                let scanned = scan
                    .recv_async()
                    .await
                    .map_err(|error| error.to_string())
                    .and_then(|scanned| scanned.map_err(|error| error.to_string()));
                match scanned {
                    Ok(scanned) => {
                        self.ids().extend(scanned);
                        true
                    }
                    Err(error) => {
                        warn!(error, "{SCAN_FAILED}");
                        false
                    }
                }
            })
            .await;
    }

    /// A fresh id, which the session goes by from then on. Minted ids grow
    /// with time, so one can never be an id the unread histories went by.
    pub fn fresh(&self) -> String {
        mint(&mut self.ids())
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
        let complete = self.complete.get().copied().unwrap_or_default();
        let mut ids = self.ids();
        if complete && !raw.is_empty() && !ids.contains(raw) {
            ids.insert(raw.to_owned());
            return raw.to_owned();
        }
        let minted = mint(&mut ids);
        warn!(provider_id = raw, id = %minted, "tool call id empty or already used; minted a fresh one");
        minted
    }

    fn ids(&self) -> MutexGuard<'_, HashSet<String>> {
        self.ids.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[cfg(test)]
    pub(crate) fn held(&self) -> HashSet<String> {
        self.ids().clone()
    }
}

/// The ids of the calls and results in the stored histories of `streams`,
/// read one stream at a time from one read of the record.
fn unread_call_ids(
    dir: &StateDir,
    session: SessionId,
    streams: &[String],
) -> Result<HashSet<String>, SessionError> {
    let mut ids = HashSet::new();
    SessionDatabase::open(dir)?.each_subagent_history::<CallRef>(session, streams, |items| {
        ids.extend(
            items
                .into_iter()
                .filter(|item| CALL_ITEM_TYPES.contains(&item.kind.as_str()))
                .filter_map(|item| item.call_id),
        );
    })?;
    Ok(ids)
}

/// A generated id none of `ids` holds, which `ids` holds from then on.
fn mint(ids: &mut HashSet<String>) -> String {
    loop {
        let id = CallId::generate().to_string();
        if ids.insert(id.clone()) {
            return id;
        }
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
    use caudra_storage::id::ItemId;
    use caudra_storage::sessions::{
        Projected, ProjectedRows, SessionRows, StoredQueuedDraft, StoredSubagent,
        StoredSubagentOutcome, UnrecordedCall,
    };
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::stored_session::open_stored_session_selective_with_cursor;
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
    const PROJECTED_RESCANNED: &str =
        "a history whose calls the load projected or found stored facts of must not be read again";

    /// How a load came by the calls of the unread history: from facts stored
    /// beside it, by projecting it, or not at all.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Opened {
        Filled,
        Projected,
        Unfilled,
    }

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

    fn state_dir() -> (TempDir, StateDir) {
        let temp = TempDir::new().unwrap();
        let dir = StateDir::from_path(temp.path().to_path_buf());
        (temp, dir)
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
        ResultOfConversation,
        ResultOfSubagent,
        SubagentHistory,
        SubagentTask(TaskId),
        Unrecorded,
        UnsentSubagentMessage,
        #[cfg(debug_assertions)]
        UnreadableOutput,
    }

    /// Which id of a subagent's task the record keeps.
    enum TaskId {
        Own,
        Parent,
        Root,
    }

    fn recorded(record: Record) -> StoredSession {
        let mut session = StoredSession::new(MODEL_SPEC, CWD);
        let result = Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: EARLIER.into(),
                content: OUTPUT.into(),
                is_error: false,
                output_ref: None,
            }],
            ..Default::default()
        };
        let (call, result): (Vec<_>, Vec<_>) =
            History::new(vec![response(&[EARLIER]).message, result])
                .into_items()
                .into_iter()
                .partition(|item| matches!(item.kind, HistoryItemKind::ToolCall { .. }));
        match record {
            Record::Output => {
                session.insert_tool_output(EARLIER.into(), ToolOutput::Plain(OUTPUT.into()));
            }
            Record::Conversation => call.into_iter().for_each(|item| session.push_message(item)),
            Record::Subagent => session.set_subagent_history(TASK.into(), call, None),
            Record::ResultOfConversation => {
                result
                    .into_iter()
                    .for_each(|item| session.push_message(item));
            }
            Record::ResultOfSubagent => session.set_subagent_history(TASK.into(), result, None),
            Record::SubagentHistory => {
                session.set_subagent_history(EARLIER.into(), Vec::new(), None)
            }
            Record::SubagentTask(id) => session.set_subagents(vec![StoredSubagent {
                tool_use_id: if matches!(id, TaskId::Own) {
                    EARLIER
                } else {
                    TASK
                }
                .into(),
                parent_tool_use_id: matches!(id, TaskId::Parent).then(|| EARLIER.into()),
                root_tool_use_id: matches!(id, TaskId::Root).then(|| EARLIER.into()),
                name: TASK.into(),
                model: None,
                thinking: None,
                fast: false,
                outcome: StoredSubagentOutcome::Unknown,
            }]),
            Record::Unrecorded => session.meta.push_unrecorded(UnrecordedCall {
                at: ItemId::generate(),
                call_id: EARLIER.into(),
                reason: OUTPUT.into(),
            }),
            Record::UnsentSubagentMessage => {
                session.meta.unsent_subagent_messages.insert(
                    EARLIER.into(),
                    vec![StoredQueuedDraft {
                        text: OUTPUT.into(),
                        paste_ranges: Vec::new(),
                    }],
                );
            }
            #[cfg(debug_assertions)]
            Record::UnreadableOutput => session.set_unreadable_tool_outputs(vec![EARLIER.into()]),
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
    #[test_case(Record::ResultOfConversation ; "a_result_of_its_conversation")]
    #[test_case(Record::ResultOfSubagent ; "a_result_of_a_subagent")]
    #[test_case(Record::SubagentHistory ; "a_subagent_history")]
    #[test_case(Record::SubagentTask(TaskId::Own) ; "a_subagents_task")]
    #[test_case(Record::SubagentTask(TaskId::Parent) ; "the_call_a_subagent_ran_under")]
    #[test_case(Record::SubagentTask(TaskId::Root) ; "the_root_call_of_a_subagent")]
    #[test_case(Record::Unrecorded ; "a_call_without_a_change_record")]
    #[test_case(Record::UnsentSubagentMessage ; "a_subagent_with_an_unsent_message")]
    #[cfg_attr(debug_assertions, test_case(Record::UnreadableOutput ; "a_stored_output_this_build_cannot_read"))]
    fn an_id_the_stored_session_went_by_is_replaced(record: Record) {
        let (_temp, dir) = state_dir();
        let session = SessionCallIds::stored(&recorded(record), &dir, &ProjectedCallIds::default());
        let (_, response) = stream(&mut CallIds::new([], &session), &[EARLIER]);
        assert_ne!(call_ids(&response), [EARLIER]);
    }

    /// A record whose subagent history `TASK` holds the unanswered call
    /// `EARLIER`, opened without reading that history in, and the calls its
    /// load came by of that history as `opened` says.
    fn opened_with_an_unread_history(
        dir: &StateDir,
        opened: Opened,
    ) -> (StoredSession, ProjectedCallIds) {
        let mut session = StoredSession::new(MODEL_SPEC, CWD);
        let unanswered = History::new(vec![response(&[EARLIER]).message]).into_items();
        session.set_subagent_history(TASK.into(), unanswered, None);
        session.save(dir).unwrap();
        #[cfg(debug_assertions)]
        if opened != Opened::Filled {
            SessionDatabase::open(dir)
                .unwrap()
                .forget_projections(session.id)
                .unwrap();
        }
        let Projected {
            session: loaded,
            projections,
            facts,
            ..
        } = open_stored_session_selective_with_cursor(session.id, dir, |_, unread| ProjectedRows {
            rows: SessionRows::default(),
            projected: if opened == Opened::Projected && unread.is_empty() {
                vec![TASK.into()]
            } else {
                Vec::new()
            },
        })
        .unwrap();
        assert!(loaded.is_deferred_stream(TASK));
        (loaded, ProjectedCallIds::of(&projections, &facts))
    }

    /// A projected history's calls come with the load, so nothing reads that
    /// history again.
    #[cfg_attr(debug_assertions, test_case(EARLIER, false, Opened::Unfilled ; "an_id_an_unread_history_went_by"))]
    #[cfg_attr(debug_assertions, test_case(FRESH, true, Opened::Unfilled ; "an_id_no_history_went_by"))]
    #[test_case(EARLIER, false, Opened::Projected ; "an_id_a_projected_history_went_by")]
    #[test_case(FRESH, true, Opened::Projected ; "an_id_no_projected_history_went_by")]
    #[test_case(EARLIER, false, Opened::Filled ; "an_id_a_history_with_stored_facts_went_by")]
    #[test_case(FRESH, true, Opened::Filled ; "an_id_no_history_with_stored_facts_went_by")]
    fn a_provider_id_is_kept_only_when_no_unread_history_went_by_it(
        raw: &str,
        kept: bool,
        opened: Opened,
    ) {
        let (_temp, dir) = state_dir();
        let (loaded, projected_ids) = opened_with_an_unread_history(&dir, opened);
        let ids = SessionCallIds::stored(&loaded, &dir, &projected_ids);
        let scans = ids.scan.lock().unwrap().is_some();

        smol::block_on(ids.scanned());
        let (_, response) = stream(&mut CallIds::new([], &ids), &[raw]);

        assert_eq!(call_ids(&response) == [raw], kept);
        assert_eq!(scans, opened == Opened::Unfilled, "{PROJECTED_RESCANNED}");
    }

    #[cfg(debug_assertions)]
    #[test]
    fn every_provider_id_is_replaced_when_an_unread_history_is_gone() {
        let (_temp, dir) = state_dir();
        let (loaded, projected) = opened_with_an_unread_history(&dir, Opened::Unfilled);
        let mut stored = crate::load_stored_session(loaded.id, &dir).unwrap();
        stored.set_subagent_history(TASK.into(), Vec::new(), None);
        stored.save(&dir).unwrap();
        let ids = SessionCallIds::stored(&loaded, &dir, &projected);

        smol::block_on(ids.scanned());
        let (_, response) = stream(&mut CallIds::new([], &ids), &[FRESH]);

        assert_ne!(call_ids(&response), [FRESH]);
    }

    #[test]
    fn an_id_the_session_minted_is_replaced() {
        let session = Arc::<SessionCallIds>::default();
        let minted = session.fresh();
        let (_, response) = stream(&mut CallIds::new([], &session), &[&minted]);
        assert_ne!(call_ids(&response), [minted.as_str()]);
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
