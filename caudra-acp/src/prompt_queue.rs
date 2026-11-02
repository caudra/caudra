use agent_client_protocol_schema::v1::{ContentBlock, Error as AcpError, SessionId, StopReason};
use caudra_agent::{AgentInput, EditableQueue, EditableQueueReceiver, QueueItemId, editable_queue};
use caudra_storage::id::CaudraId;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::dispatch::ext_response;
use crate::errors::{invalid_request, invalid_target, parse_params};
use crate::locked;
use crate::outbound::{Caller, Outbound, Pending};
use crate::server::Server;
use crate::session::{SessionState, Submission};
use crate::turn::{Delivery, Echo, Leftover, PromptDirective, PromptIdentity};

pub(crate) const QUEUE_LIST: &str = "_caudra/queue/list";
pub(crate) const QUEUE_EDIT: &str = "_caudra/queue/edit";
/// Takes a prompt out of the queue and answers it `cancelled`.
pub(crate) const QUEUE_REMOVE: &str = "_caudra/queue/remove";
pub(crate) const QUEUE_MOVE: &str = "_caudra/queue/move";
/// Tells every connection attached to a session what its queue holds now.
const QUEUE_CHANGED: &str = "_caudra/queue/changed";
const QUEUE_COMPACT: &str = "/compact runs at once, so it cannot wait in the queue";
const UNKNOWN_QUEUED: &str = "no prompt waits in the session's queue under this id";
const QUEUED_TWICE: &str = "a prompt already waits in the session's queue under this id";

/// A prompt waiting for a turn of its own, whose `session/prompt` is answered
/// when that turn ends.
struct QueuedPrompt {
    request: Caller,
    identity: PromptIdentity,
    input: AgentInput,
    echo: Echo,
    /// The prompt as its client sent it, which a listing shows.
    prompt: Vec<ContentBlock>,
}

impl QueuedPrompt {
    fn into_leftover(self) -> Leftover {
        Leftover::new(self.request, self.identity, self.input, self.echo)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct QueueEntry {
    prompt_id: String,
    /// What the prompt is stored under once it runs, as its client named it
    /// or as the session picked when it was queued.
    message_id: Option<CaudraId>,
    prompt: Vec<ContentBlock>,
}

#[derive(Serialize)]
struct Listing {
    items: Vec<QueueEntry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct QueueTarget {
    session_id: SessionId,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct QueuedTarget {
    session_id: SessionId,
    prompt_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct QueueEdit {
    session_id: SessionId,
    prompt_id: String,
    prompt: Vec<ContentBlock>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct QueueMove {
    session_id: SessionId,
    prompt_id: String,
    index: usize,
}

/// The prompts a session's clients sent with `delivery: "queue"` while a turn
/// ran, in the order they run once it ends. Every change happens under the
/// session's pending lock, so none races the turn that takes the front.
pub(crate) struct PromptQueue {
    items: EditableQueue<QueuedPrompt>,
    front: EditableQueueReceiver<QueuedPrompt>,
}

impl Default for PromptQueue {
    fn default() -> Self {
        let (items, front) = editable_queue();
        Self { items, front }
    }
}

impl PromptQueue {
    /// Takes the front prompt out of the queue to start the next turn.
    pub(crate) fn next(&self, outbound: &Outbound, sid: &SessionId) -> Option<Leftover> {
        let (_, front) = self.front.pop()?;
        self.announce(outbound, sid);
        Some(front.into_leftover())
    }

    /// Answers every queued prompt as `end` and empties the queue.
    pub(crate) fn answer_all(
        &self,
        outbound: &Outbound,
        sid: &SessionId,
        end: &Result<StopReason, AcpError>,
    ) {
        let drained = self.items.drain();
        if drained.is_empty() {
            return;
        }
        for (_, queued) in drained {
            queued.into_leftover().answer(outbound, end);
        }
        self.announce(outbound, sid);
    }

    fn push(&self, queued: QueuedPrompt) -> Result<(), AcpError> {
        let id = &queued.identity.id;
        if self.named(id).is_ok() {
            return Err(invalid_target(&format!("{QUEUED_TWICE}: {id}")));
        }
        self.items.push(queued);
        Ok(())
    }

    /// What `read` makes of the first queued prompt it reads anything from.
    fn find_map<R>(&self, read: impl Fn(QueueItemId, &QueuedPrompt) -> Option<R>) -> Option<R> {
        self.items
            .entries(|id, queued, _| read(id, queued))
            .into_iter()
            .flatten()
            .next()
    }

    fn named(&self, prompt_id: &str) -> Result<QueueItemId, AcpError> {
        self.find_map(|id, queued| (queued.identity.id == prompt_id).then_some(id))
            .ok_or_else(|| unknown_queued(prompt_id))
    }

    fn listing(&self) -> Vec<QueueEntry> {
        self.items.entries(|_, queued, _| QueueEntry {
            prompt_id: queued.identity.id.clone(),
            message_id: queued.input.message_id,
            prompt: queued.prompt.clone(),
        })
    }

    fn announce(&self, outbound: &Outbound, sid: &SessionId) {
        let items = self.listing();
        outbound.notify_ext(QUEUE_CHANGED, json!({ "sessionId": sid, "items": items }));
    }
}

fn unknown_queued(prompt_id: &str) -> AcpError {
    invalid_target(&format!("{UNKNOWN_QUEUED}: {prompt_id}"))
}

impl SessionState {
    /// Puts a prompt sent while a turn runs at the back of the queue.
    pub(crate) fn enqueue(
        &self,
        pending: &Pending,
        caller: Caller,
        directive: PromptDirective,
        blocks: &[ContentBlock],
    ) -> Result<(), AcpError> {
        let Submission::Turn(input) = self.submission(blocks, directive.message)? else {
            return Err(invalid_request(QUEUE_COMPACT));
        };
        pending.queue.push(QueuedPrompt {
            echo: self.echo(&caller, &input, Delivery::Queue),
            request: caller,
            identity: directive.identity,
            input: *input,
            prompt: blocks.to_vec(),
        })?;
        pending.queue.announce(&self.outbound, &self.id());
        Ok(())
    }

    /// Takes the queued prompt `caller` sent out of the queue, answering it
    /// `cancelled`. `false` when none of its prompts waits there.
    pub(crate) fn withdraw_queued(&self, caller: &Caller) -> bool {
        let pending = locked(&self.pending);
        let Some(id) = pending
            .queue
            .find_map(|id, queued| (queued.request == *caller).then_some(id))
        else {
            return false;
        };
        self.withdraw(&pending, id);
        true
    }

    fn remove_queued(&self, prompt_id: &str) -> Result<(), AcpError> {
        let pending = locked(&self.pending);
        let id = pending.queue.named(prompt_id)?;
        self.withdraw(&pending, id);
        Ok(())
    }

    fn withdraw(&self, pending: &Pending, id: QueueItemId) {
        if let Some(queued) = pending.queue.items.remove(id) {
            queued
                .into_leftover()
                .answer(&self.outbound, &Ok(StopReason::Cancelled));
            pending.queue.announce(&self.outbound, &self.id());
        }
    }

    /// Replaces a queued prompt with `blocks`, read as a prompt sent now
    /// would be, and stored under the message id it already had.
    fn revise_queued(&self, prompt_id: &str, blocks: Vec<ContentBlock>) -> Result<(), AcpError> {
        let message = locked(&self.pending)
            .queue
            .find_map(|_, queued| {
                (queued.identity.id == prompt_id).then_some(queued.input.message_id)
            })
            .ok_or_else(|| unknown_queued(prompt_id))?;
        let Submission::Turn(input) = self.submission(&blocks, message)? else {
            return Err(invalid_request(QUEUE_COMPACT));
        };
        let pending = locked(&self.pending);
        let id = pending.queue.named(prompt_id)?;
        pending.queue.items.update(id, |queued| {
            queued.echo = self.echo(&queued.request, &input, Delivery::Queue);
            queued.input = *input;
            queued.prompt = blocks;
        });
        pending.queue.announce(&self.outbound, &self.id());
        Ok(())
    }

    fn move_queued(&self, prompt_id: &str, index: usize) -> Result<(), AcpError> {
        let pending = locked(&self.pending);
        let id = pending.queue.named(prompt_id)?;
        pending.queue.items.move_to(id, index);
        pending.queue.announce(&self.outbound, &self.id());
        Ok(())
    }
}

impl Server {
    pub(crate) fn queue_request(&self, method: &str, caller: Caller, raw: &Value) {
        let connection = caller.connection;
        let done = || ext_response(&json!({}));
        let result = match method {
            QUEUE_LIST => parse_params::<QueueTarget>(raw).and_then(|target| {
                let state = self.attached(&target.session_id, connection)?;
                let items = locked(&state.pending).queue.listing();
                ext_response(&Listing { items })
            }),
            QUEUE_EDIT => parse_params::<QueueEdit>(raw).and_then(|edit| {
                self.attached(&edit.session_id, connection)?
                    .revise_queued(&edit.prompt_id, edit.prompt)?;
                done()
            }),
            QUEUE_REMOVE => parse_params::<QueuedTarget>(raw).and_then(|target| {
                self.attached(&target.session_id, connection)?
                    .remove_queued(&target.prompt_id)?;
                done()
            }),
            QUEUE_MOVE => parse_params::<QueueMove>(raw).and_then(|moved| {
                self.attached(&moved.session_id, connection)?
                    .move_queued(&moved.prompt_id, moved.index)?;
                done()
            }),
            _ => Err(AcpError::method_not_found()),
        };
        self.respond(caller, result);
    }
}

#[cfg(test)]
mod tests {
    use agent_client_protocol_schema::v1::{ErrorCode, RequestId};
    use caudra_agent::session::{EnvelopeSender, SessionEvents};
    use caudra_agent::types::AgentEvent;
    use caudra_agent::{DoneReason, Envelope};
    use caudra_providers::TokenUsage;
    use flume::Receiver;
    use test_case::test_case;

    use super::*;
    use crate::dispatch::SESSION_CANCEL;
    use crate::outbound::CANCEL_REQUEST_METHOD;
    use crate::test_support::{
        CANCELLED, FIXTURE_MESSAGE_ID, FIXTURE_SESSION_ID, PROMPT_ID, SECOND_PROMPT_ID, TestServer,
        USER_MESSAGE_CHUNK, no_server, owed_request, web_fixture,
    };
    use crate::translate::META_NAMESPACE;
    use crate::turn::{DELIVERY_QUEUE, META_DELIVERY, META_MESSAGE_ID, META_PROMPT_ID};

    const SESSION_PROMPT: &str = "session/prompt";
    const RUNNING: &str = "rename foo to bar";
    const FIRST: &str = "then rename baz";
    const SECOND: &str = "then run the tests";
    const THIRD: &str = "then commit";
    const EDITED: &str = "then rename qux";
    const TURN_FAILURE: &str = "the provider is overloaded";
    const THIRD_PROMPT_ID: i64 = 9;
    const QUEUE_REQUEST_ID: i64 = 20;
    const TURN_RUN: u64 = 1;
    const END_TURN: &str = "end_turn";

    fn request(id: i64, method: &str, params: Value) -> Value {
        json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
    }

    fn prompt(id: i64, sid: &SessionId, text: &str, meta: Value) -> Value {
        let params = json!({
            "sessionId": sid,
            "prompt": [{"type": "text", "text": text}],
            "_meta": meta,
        });
        request(id, SESSION_PROMPT, params)
    }

    /// A prompt for the queue, whose text is its id too.
    fn queued(id: i64, sid: &SessionId, text: &str) -> Value {
        let meta = json!({META_PROMPT_ID: text, META_NAMESPACE: {META_DELIVERY: DELIVERY_QUEUE}});
        prompt(id, sid, text, meta)
    }

    fn queue_request(test: &mut TestServer, method: &str, params: Value) -> Value {
        let mut params = params;
        params["sessionId"] = json!(test.sid);
        test.server
            .handle_message(request(QUEUE_REQUEST_ID, method, params));
        reply(test, QUEUE_REQUEST_ID)
    }

    /// A session running a turn, and what its agent is handed next.
    fn running() -> (TestServer, Receiver<AgentInput>) {
        let mut test = TestServer::with_session();
        let (input_tx, inputs) = flume::unbounded();
        test.session_mut().headless_mut().input_tx = input_tx;
        let sid = test.sid.clone();
        test.server
            .handle_message(prompt(PROMPT_ID, &sid, RUNNING, json!({})));
        assert_eq!(inputs.try_recv().unwrap().message, RUNNING);
        (test, inputs)
    }

    fn queue_all(test: &mut TestServer, texts: &[&str]) {
        let sid = test.sid.clone();
        for (id, text) in (SECOND_PROMPT_ID..).zip(texts) {
            test.server.handle_message(queued(id, &sid, text));
        }
    }

    /// The session's agent events come from the returned sender, and its
    /// pump answers prompts the way a live session does.
    fn pumped(test: &mut TestServer) -> EnvelopeSender {
        let (event_tx, _, events) = SessionEvents::channel(Default::default());
        let mut pump = test.session_mut().event_pump(no_server(), None);
        pump.events = events;
        pump.spawn();
        event_tx
    }

    fn turn_event(event: AgentEvent) -> Envelope {
        Envelope {
            event,
            task: None,
            subagent: None,
            run_id: TURN_RUN,
            workflow: None,
        }
    }

    /// The answer to request `id`, past what the session sends meanwhile.
    fn reply(test: &TestServer, id: i64) -> Value {
        loop {
            let message = test.awaited_message();
            if message["id"] == id {
                return message;
            }
        }
    }

    /// The prompt ids each `_caudra/queue/changed` sent so far lists.
    fn changes(test: &TestServer) -> Vec<Vec<String>> {
        test.frames
            .try_iter()
            .map(|frame| frame.message())
            .filter(|message| message["method"] == QUEUE_CHANGED)
            .map(|message| prompt_ids(&message["params"]))
            .collect()
    }

    fn prompt_ids(listing: &Value) -> Vec<String> {
        listing["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["promptId"].as_str().unwrap().to_owned())
            .collect()
    }

    fn listed(test: &mut TestServer) -> Vec<String> {
        prompt_ids(&queue_request(test, QUEUE_LIST, json!({}))["result"])
    }

    fn queued_messages(test: &TestServer) -> Vec<String> {
        locked(&test.session().pending)
            .queue
            .items
            .entries(|_, queued, _| queued.input.message.clone())
    }

    #[test]
    fn a_queued_prompt_runs_once_the_turn_ahead_of_it_ends() {
        let (mut test, inputs) = running();
        let events = pumped(&mut test);

        queue_all(&mut test, &[FIRST]);

        assert!(inputs.is_empty(), "a queued prompt waits for the turn");
        assert_eq!(changes(&test), [[FIRST]]);
        events
            .send(turn_event(AgentEvent::Done {
                usage: TokenUsage::default(),
                num_turns: 1,
                reason: DoneReason::EndTurn,
            }))
            .unwrap();
        assert_eq!(reply(&test, PROMPT_ID)["result"]["stopReason"], END_TURN);
        assert_eq!(inputs.recv().unwrap().message, FIRST);
        assert_eq!(changes(&test), [Vec::<String>::new()]);
        assert_eq!(
            owed_request(&test.session().pending),
            Some(RequestId::Number(SECOND_PROMPT_ID))
        );
    }

    /// A queued prompt is listed under the id it is stored under, and its
    /// own client, which waited for it to run, is shown it once under that
    /// id when its turn starts.
    #[test]
    fn a_queued_prompt_is_shown_to_its_sender_once_under_its_message_id() {
        let (mut test, inputs) = running();
        let events = pumped(&mut test);
        let sid = test.sid.clone();
        let mut sent = queued(SECOND_PROMPT_ID, &sid, FIRST);
        sent["params"]["_meta"][META_NAMESPACE][META_MESSAGE_ID] = json!(FIXTURE_MESSAGE_ID);
        test.server.handle_message(sent);
        let listing = queue_request(&mut test, QUEUE_LIST, json!({}));
        assert_eq!(
            listing["result"]["items"][0]["messageId"],
            FIXTURE_MESSAGE_ID
        );

        for _ in 0..2 {
            events
                .send(turn_event(AgentEvent::Done {
                    usage: TokenUsage::default(),
                    num_turns: 1,
                    reason: DoneReason::EndTurn,
                }))
                .unwrap();
        }
        reply(&test, PROMPT_ID);
        assert_eq!(inputs.recv().unwrap().message, FIRST);
        let frames: Vec<Value> = std::iter::from_fn(|| {
            let message = test.awaited_message();
            (message["id"] != SECOND_PROMPT_ID).then_some(message)
        })
        .collect();

        let echoes: Vec<&Value> = frames
            .iter()
            .map(|frame| &frame["params"]["update"])
            .filter(|update| update["sessionUpdate"] == USER_MESSAGE_CHUNK)
            .collect();
        assert_eq!(echoes.len(), 1, "{frames:#?}");
        assert_eq!(echoes[0]["messageId"], FIXTURE_MESSAGE_ID);
        assert_eq!(echoes[0]["content"]["text"], FIRST);
    }

    #[test]
    fn a_queued_prompt_is_listed_under_the_message_id_the_session_picked() {
        let (mut test, _inputs) = running();

        queue_all(&mut test, &[FIRST]);

        let listing = queue_request(&mut test, QUEUE_LIST, json!({}));
        let stored_under = locked(&test.session().pending)
            .queue
            .find_map(|_, queued| queued.input.message_id)
            .unwrap();
        assert_eq!(
            listing["result"]["items"][0]["messageId"],
            json!(stored_under)
        );
    }

    #[test]
    fn a_turn_that_fails_answers_its_queue_with_the_failure() {
        let (mut test, inputs) = running();
        let events = pumped(&mut test);
        queue_all(&mut test, &[FIRST]);

        events
            .send(turn_event(AgentEvent::Error {
                message: TURN_FAILURE.into(),
            }))
            .unwrap();

        let failed = reply(&test, PROMPT_ID);
        assert_eq!(reply(&test, SECOND_PROMPT_ID)["error"], failed["error"]);
        assert!(inputs.is_empty(), "no queued prompt runs after a failure");
        assert_eq!(owed_request(&test.session().pending), None);
    }

    #[test]
    fn a_cancel_answers_every_queued_prompt_cancelled() {
        let (mut test, _inputs) = running();
        queue_all(&mut test, &[FIRST, SECOND]);
        let sid = test.sid.clone();

        test.server.handle_message(
            json!({"jsonrpc": "2.0", "method": SESSION_CANCEL, "params": {"sessionId": sid}}),
        );

        for id in [SECOND_PROMPT_ID, THIRD_PROMPT_ID] {
            assert_eq!(reply(&test, id)["result"]["stopReason"], CANCELLED);
        }
        assert!(listed(&mut test).is_empty());
    }

    #[test]
    fn cancelling_a_queued_request_withdraws_only_that_prompt() {
        let (mut test, _inputs) = running();
        queue_all(&mut test, &[FIRST, SECOND]);

        test.server.handle_message(json!({
            "jsonrpc": "2.0",
            "method": CANCEL_REQUEST_METHOD,
            "params": {"requestId": SECOND_PROMPT_ID},
        }));

        assert_eq!(
            reply(&test, SECOND_PROMPT_ID)["result"]["stopReason"],
            CANCELLED
        );
        assert_eq!(listed(&mut test), [SECOND]);
        assert_eq!(
            owed_request(&test.session().pending),
            Some(RequestId::Number(PROMPT_ID)),
            "the running turn goes on"
        );
    }

    #[test_case(0, &[THIRD, FIRST, SECOND] ; "to_the_front")]
    #[test_case(9, &[FIRST, SECOND, THIRD] ; "past_the_end")]
    fn a_queued_prompt_moves_to_the_index_asked(index: usize, order: &[&str]) {
        let (mut test, _inputs) = running();
        queue_all(&mut test, &[FIRST, SECOND, THIRD]);
        changes(&test);
        let sid = test.sid.clone();

        test.server.handle_message(request(
            QUEUE_REQUEST_ID,
            QUEUE_MOVE,
            json!({"sessionId": sid, "promptId": THIRD, "index": index}),
        ));

        let [changed, moved] = [test.next_message(), test.next_message()];
        assert_eq!(changed["method"], QUEUE_CHANGED);
        assert_eq!(prompt_ids(&changed["params"]), order);
        assert_eq!(moved["result"], json!({}));
        assert_eq!(listed(&mut test), order);
    }

    #[test]
    fn an_edit_replaces_what_the_queued_prompt_says_under_its_message_id() {
        let (mut test, _inputs) = running();
        queue_all(&mut test, &[FIRST, SECOND]);
        let message_id = |test: &TestServer| {
            locked(&test.session().pending).queue.find_map(|_, queued| {
                (queued.identity.id == FIRST).then_some(queued.input.message_id)
            })
        };
        let stored_under = message_id(&test);

        queue_request(
            &mut test,
            QUEUE_EDIT,
            json!({"promptId": FIRST, "prompt": [{"type": "text", "text": EDITED}]}),
        );

        assert_eq!(queued_messages(&test), [EDITED, SECOND]);
        assert_eq!(message_id(&test), stored_under);
        let listing = queue_request(&mut test, QUEUE_LIST, json!({}));
        assert_eq!(listing["result"]["items"][0]["prompt"][0]["text"], EDITED);
    }

    #[test]
    fn removing_a_queued_prompt_answers_it_cancelled() {
        let (mut test, _inputs) = running();
        queue_all(&mut test, &[FIRST, SECOND]);
        let sid = test.sid.clone();

        test.server.handle_message(request(
            QUEUE_REQUEST_ID,
            QUEUE_REMOVE,
            json!({"sessionId": sid, "promptId": FIRST}),
        ));

        let withdrawn = reply(&test, SECOND_PROMPT_ID);
        assert_eq!(withdrawn["result"]["stopReason"], CANCELLED);
        assert_eq!(reply(&test, QUEUE_REQUEST_ID)["result"], json!({}));
        assert_eq!(listed(&mut test), [SECOND]);
    }

    #[test_case(QUEUE_EDIT, json!({"prompt": [{"type": "text", "text": EDITED}]}) ; "edit")]
    #[test_case(QUEUE_REMOVE, json!({}) ; "remove")]
    #[test_case(QUEUE_MOVE, json!({"index": 0}) ; "move")]
    fn a_request_naming_no_queued_prompt_is_refused(method: &str, params: Value) {
        let (mut test, _inputs) = running();
        queue_all(&mut test, &[FIRST]);
        let mut params = params;
        params["promptId"] = json!(SECOND);

        let refused = queue_request(&mut test, method, params);

        assert_eq!(
            refused["error"]["code"],
            i32::from(ErrorCode::InvalidParams)
        );
        assert_eq!(
            refused["error"]["message"],
            format!("{UNKNOWN_QUEUED}: {SECOND}")
        );
    }

    #[test]
    fn a_prompt_id_already_queued_is_refused() {
        let (mut test, _inputs) = running();
        queue_all(&mut test, &[FIRST]);
        let sid = test.sid.clone();

        test.server
            .handle_message(queued(THIRD_PROMPT_ID, &sid, FIRST));

        let refused = reply(&test, THIRD_PROMPT_ID);
        assert_eq!(
            refused["error"]["message"],
            format!("{QUEUED_TWICE}: {FIRST}")
        );
        assert_eq!(listed(&mut test), [FIRST]);
    }

    #[test]
    fn compact_cannot_wait_in_the_queue() {
        let (mut test, _inputs) = running();

        queue_all(&mut test, &["/compact"]);

        let refused = reply(&test, SECOND_PROMPT_ID);
        assert_eq!(
            refused["error"]["code"],
            i32::from(ErrorCode::InvalidRequest)
        );
        assert_eq!(refused["error"]["message"], QUEUE_COMPACT);
    }

    /// Checks `params` against the web client's fixture `name` under the
    /// fixture's session id, then readdresses them to the test session.
    fn as_fixture(name: &str, params: &mut Value, sid: &SessionId) {
        params["sessionId"] = json!(FIXTURE_SESSION_ID);
        web_fixture(name, params);
        params["sessionId"] = json!(sid);
    }

    /// What the web client parses: the prompt it queues, the queue as listed
    /// and as announced, and how it edits, moves and removes a prompt.
    #[test]
    fn the_queue_speaks_what_the_web_client_reads() {
        let (mut test, _inputs) = running();
        let sid = test.sid.clone();
        let mut sent = queued(SECOND_PROMPT_ID, &sid, FIRST);
        sent["params"]["_meta"][META_NAMESPACE][META_MESSAGE_ID] = json!(FIXTURE_MESSAGE_ID);
        as_fixture("prompt-queued", &mut sent["params"], &sid);

        test.server.handle_message(sent);

        let mut changed = test
            .frames
            .try_iter()
            .map(|frame| frame.message())
            .find(|message| message["method"] == QUEUE_CHANGED)
            .expect("the queue is announced");
        as_fixture("queue-changed", &mut changed["params"], &sid);
        let listing = queue_request(&mut test, QUEUE_LIST, json!({}));
        web_fixture("queue-list", &listing["result"]);
        let changes = [
            (
                "queue-edit",
                QUEUE_EDIT,
                json!({"promptId": FIRST, "prompt": [{"type": "text", "text": EDITED}]}),
            ),
            (
                "queue-move",
                QUEUE_MOVE,
                json!({"promptId": FIRST, "index": 0}),
            ),
            ("queue-remove", QUEUE_REMOVE, json!({"promptId": FIRST})),
        ];
        for (name, method, mut params) in changes {
            as_fixture(name, &mut params, &sid);
            test.server
                .handle_message(request(QUEUE_REQUEST_ID, method, params));
            assert_eq!(
                reply(&test, QUEUE_REQUEST_ID)["result"],
                json!({}),
                "{name}"
            );
        }
    }

    #[test]
    fn a_queued_prompt_with_no_turn_running_starts_one() {
        let mut test = TestServer::with_session();
        let (input_tx, inputs) = flume::unbounded();
        test.session_mut().headless_mut().input_tx = input_tx;

        queue_all(&mut test, &[FIRST]);

        assert_eq!(inputs.try_recv().unwrap().message, FIRST);
        assert!(changes(&test).is_empty());
        assert_eq!(
            owed_request(&test.session().pending),
            Some(RequestId::Number(SECOND_PROMPT_ID))
        );
    }
}
