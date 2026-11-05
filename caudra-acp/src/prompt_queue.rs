use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use agent_client_protocol_schema::v1::{ContentBlock, Error as AcpError, SessionId};
use caudra_agent::session::control::{
    ControlError, QueueAdmission, QueueLane, QueueListing, QueuePrompt, QueueRequest,
    SessionCommand,
};
use caudra_agent::{AgentInput, PromptAdmission, QueueDelivery, QueueItemId};
use caudra_storage::id::CaudraId;
use serde::Deserialize;
use serde_json::{Value, json};
use tracing::warn;

use crate::dispatch::ext_response;
use crate::errors::{STEER_COMPACT, control_error, invalid_request, parse_params, session_ended};
use crate::locked;
use crate::outbound::{Caller, Outbound};
use crate::owner::Owner;
use crate::server::Server;
use crate::session::{SessionState, Submission};
use crate::turn::{Delivery, Prompt, PromptDirective};

pub(crate) const QUEUE_LIST: &str = "_caudra/queue/list";
pub(crate) const META_QUEUE: &str = "queue";
pub(crate) const QUEUE_EDIT: &str = "_caudra/queue/edit";
/// Takes a prompt out of the queue and answers it `cancelled`.
pub(crate) const QUEUE_REMOVE: &str = "_caudra/queue/remove";
pub(crate) const QUEUE_MOVE: &str = "_caudra/queue/move";
pub(crate) const QUEUE_ADMISSION: &str = "_caudra/queue/admission";
pub(crate) const QUEUE_DELIVERY: &str = "_caudra/queue/delivery";
/// Tells every connection attached to a session what its queue holds now.
pub(crate) const QUEUE_CHANGED: &str = "_caudra/queue/changed";
const EDIT_INTO_COMPACT: &str = "a queued prompt cannot be edited into /compact";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct QueueTarget {
    session_id: SessionId,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OwnerTarget {
    id: QueueItemId,
    expected_revision: u64,
}

#[derive(Deserialize)]
struct OwnerEdit {
    #[serde(flatten)]
    target: OwnerTarget,
    prompt: Vec<ContentBlock>,
}

#[derive(Deserialize)]
struct OwnerMove {
    #[serde(flatten)]
    target: OwnerTarget,
    up: bool,
}

#[derive(Deserialize)]
struct OwnerAdmission {
    #[serde(flatten)]
    target: OwnerTarget,
    admission: PromptAdmission,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OwnerDelivery {
    expected_revision: u64,
    delivery: DeliveryMode,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum DeliveryMode {
    Separate,
    Batch,
}

enum Mutation {
    Edit(Box<AgentInput>),
    Move(bool),
    Remove,
    Admission(PromptAdmission),
}

type AdmissionFuture = Pin<Box<dyn Future<Output = Result<QueueAdmission, ControlError>> + Send>>;

type MutationFuture = Pin<Box<dyn Future<Output = Result<bool, ControlError>> + Send>>;

impl Mutation {
    fn apply(self, owner: &Owner, target: OwnerTarget) -> MutationFuture {
        let id = target.id;
        let expected_revision = Some(target.expected_revision);
        match self {
            Self::Edit(input) => {
                let changed = owner.command(move |reply| {
                    SessionCommand::Queue(QueueRequest::Edit {
                        id,
                        expected_revision,
                        input,
                        reply,
                    })
                });
                Box::pin(changed)
            }
            Self::Move(up) => {
                let changed = owner.command(move |reply| {
                    SessionCommand::Queue(QueueRequest::Move {
                        id,
                        expected_revision,
                        up,
                        reply,
                    })
                });
                Box::pin(changed)
            }
            Self::Remove => {
                let changed = owner.command(move |reply| {
                    SessionCommand::Queue(QueueRequest::Remove {
                        id,
                        expected_revision,
                        reply,
                    })
                });
                Box::pin(async move { changed.await.map(|removed| removed.is_some()) })
            }
            Self::Admission(admission) => {
                let changed = owner.command(move |reply| {
                    SessionCommand::Queue(QueueRequest::SetAdmission {
                        id,
                        expected_revision,
                        admission,
                        reply,
                    })
                });
                Box::pin(changed)
            }
        }
    }
}

/// A session's queue as `_caudra/queue/list` and `_caudra/queue/changed`
/// show it.
pub(crate) fn queue_listing(listing: QueueListing) -> Value {
    let items: Vec<_> = listing
        .entries
        .into_iter()
        .map(|entry| {
            let lane = match entry.lane {
                QueueLane::Submitted => "submitted",
                QueueLane::Queue => "queue",
                QueueLane::Steer => "steer",
                QueueLane::Interrupt => "interrupt",
                QueueLane::Held => "held",
                QueueLane::Compact => "compact",
            };
            let controller = entry
                .controller
                .map(|controller| json!({"id": controller.id, "label": controller.label}));
            json!({
                "id": entry.id,
                "messageId": entry.message_id,
                "lane": lane,
                "controller": controller,
                "summary": entry.summary,
                "editing": entry.editing,
            })
        })
        .collect();
    let delivery = match listing.delivery {
        QueueDelivery::Separate => "separate",
        QueueDelivery::TogetherNextTurn => "batch",
    };
    json!({"revision": listing.revision, "delivery": delivery, "items": items})
}

/// Tells every connection attached to session `sid` what its queue holds,
/// as [`queue_listing`] shows it.
pub(crate) fn announce_queue(outbound: &Outbound, sid: &SessionId, queue: &Value) {
    outbound.notify_ext(
        QUEUE_CHANGED,
        json!({"sessionId": sid, "revision": queue["revision"], "delivery": queue["delivery"], "items": queue["items"]}),
    );
}

impl SessionState {
    fn queue_request(&self, method: &str, caller: Caller, raw: &Value) {
        let outbound = self.outbound.clone();
        if method == QUEUE_LIST {
            let listing = self.listing();
            self.owner.dispatch(async move {
                let result = listing
                    .await
                    .map_err(control_error)
                    .and_then(|listing| ext_response(&queue_listing(listing)));
                outbound.reply(caller, result);
            });
            return;
        }
        let changed: MutationFuture = if method == QUEUE_DELIVERY {
            let target = match parse_params::<OwnerDelivery>(raw) {
                Ok(target) => target,
                Err(error) => return outbound.reply(caller, Err(error)),
            };
            let changed = self.owner.command(move |reply| {
                SessionCommand::Queue(QueueRequest::SetDelivery {
                    delivery: match target.delivery {
                        DeliveryMode::Separate => QueueDelivery::Separate,
                        DeliveryMode::Batch => QueueDelivery::TogetherNextTurn,
                    },
                    expected_revision: Some(target.expected_revision),
                    reply,
                })
            });
            Box::pin(async move { changed.await.map(|()| true) })
        } else {
            let parsed = match method {
                QUEUE_EDIT => parse_params::<OwnerEdit>(raw).and_then(|edit| {
                    let Submission::Turn(input) = self.submission(&edit.prompt, None)? else {
                        return Err(invalid_request(EDIT_INTO_COMPACT));
                    };
                    Ok((edit.target, Mutation::Edit(input)))
                }),
                QUEUE_MOVE => parse_params::<OwnerMove>(raw)
                    .map(|moved| (moved.target, Mutation::Move(moved.up))),
                QUEUE_REMOVE => {
                    parse_params::<OwnerTarget>(raw).map(|target| (target, Mutation::Remove))
                }
                QUEUE_ADMISSION => parse_params::<OwnerAdmission>(raw)
                    .map(|admission| (admission.target, Mutation::Admission(admission.admission))),
                _ => Err(AcpError::method_not_found()),
            };
            let (target, mutation) = match parsed {
                Ok(parsed) => parsed,
                Err(error) => return outbound.reply(caller, Err(error)),
            };
            mutation.apply(&self.owner, target)
        };
        let listing = self.listing();
        let sid = self.id();
        self.owner.dispatch(async move {
            let result = async {
                let changed = changed.await;
                let applied = matches!(changed, Ok(true));
                let outcome = match changed {
                    Ok(applied) => {
                        json!({"status": if applied { "applied" } else { "notApplied" }})
                    }
                    Err(ControlError::StaleQueue { expected, actual }) => {
                        json!({"status": "stale", "expectedRevision": expected, "actualRevision": actual})
                    }
                    Err(ControlError::QueueEditing { id }) => {
                        json!({"status": "notApplied", "reason": "beingEdited", "id": id})
                    }
                    Err(error) => return Err(control_error(error)),
                };
                let queue = queue_listing(listing.await.map_err(control_error)?);
                if applied {
                    announce_queue(&outbound, &sid, &queue);
                }
                ext_response(&json!({"outcome": outcome, "queue": queue}))
            }.await;
            outbound.reply(caller, result);
        });
    }

    /// What the session's queue holds, once whatever was asked of it before
    /// was applied.
    fn listing(&self) -> impl Future<Output = Result<QueueListing, ControlError>> + Send + use<> {
        self.owner
            .command(|reply| SessionCommand::Queue(QueueRequest::List { reply }))
    }

    /// Hands a prompt to the session's queue under its message id, once
    /// [`Turns::admits`] lets it in. Its receipt, or the turn that takes it
    /// in, answers it.
    pub(crate) fn queue_prompt(
        &self,
        caller: Caller,
        directive: PromptDirective,
        blocks: &[ContentBlock],
    ) -> Result<(), AcpError> {
        {
            let pending = locked(&self.pending);
            if pending.agent_gone {
                return Err(session_ended());
            }
            pending.turns.admits(directive.delivery)?;
        }
        let group = directive.message.unwrap_or_else(CaudraId::generate);
        let submission = self.submission(blocks, Some(group))?;
        let delivery = directive.delivery;
        let compact = matches!(submission, Submission::Compact);
        if compact && delivery == Delivery::Steer {
            return Err(invalid_request(STEER_COMPACT));
        }
        let controller = {
            let mut pending = locked(&self.pending);
            let controller = pending.turns.controller(caller.connection, &self.outbound);
            pending.turns.push(Prompt::new(
                group,
                caller,
                directive,
                controller.clone(),
                compact,
            ))?;
            controller
        };
        let admitting: AdmissionFuture = match submission {
            Submission::Compact => Box::pin(self.owner.command(move |reply| {
                SessionCommand::Queue(QueueRequest::Compact {
                    message_id: group,
                    controller,
                    reply,
                })
            })),
            Submission::Turn(input) => {
                let admission = match delivery {
                    Delivery::Start | Delivery::Queue => PromptAdmission::Queue,
                    Delivery::Steer => PromptAdmission::Steer,
                    Delivery::Interrupt => PromptAdmission::Interrupt,
                };
                Box::pin(self.owner.command(move |reply| {
                    SessionCommand::Queue(QueueRequest::Submit {
                        prompt: QueuePrompt::Prepared(input),
                        admission,
                        controller: Some(controller),
                        reply,
                    })
                }))
            }
        };
        let listing = self
            .owner
            .spawned()
            .filter(|_| delivery != Delivery::Start)
            .map(|handle| handle.queue.listing());
        let pending = Arc::clone(&self.pending);
        let outbound = self.outbound.clone();
        let sid = self.id();
        self.owner.dispatch(async move {
            let outcome = admitting.await.map_err(control_error);
            let taken = locked(&pending).turns.receipt(group, outcome, &outbound);
            if taken && let Some(listing) = listing {
                announce_queue(&outbound, &sid, &queue_listing(listing));
            }
        });
        Ok(())
    }

    /// Takes the prompt `caller` sent out of the queue. Its removal answers
    /// it `cancelled`, as any other does. `false` when none of its prompts
    /// waits there.
    pub(crate) fn withdraw_queued(&self, caller: &Caller) -> bool {
        let Some(id) = locked(&self.pending).turns.queued_item(caller) else {
            return false;
        };
        let removing = self.owner.command(move |reply| {
            SessionCommand::Queue(QueueRequest::Remove {
                id,
                expected_revision: None,
                reply,
            })
        });
        self.owner.dispatch(async move {
            if let Err(error) = removing.await {
                warn!(%id, %error, "a queued prompt could not be withdrawn");
            }
        });
        true
    }
}

impl Server {
    pub(crate) fn queue_request(&self, method: &str, caller: Caller, raw: &Value) {
        match parse_params::<QueueTarget>(raw)
            .and_then(|target| self.attached(&target.session_id, caller.connection))
        {
            Ok(state) => state.queue_request(method, caller, raw),
            Err(error) => self.respond(caller, Err(error)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use agent_client_protocol_schema::v1::{ErrorCode, RequestId};
    use caudra_agent::session::EnvelopeSender;
    use caudra_agent::session::control::{
        Controller, QueueControl, QueueEntrySnapshot, QueueItem, QueueRemoval, QueuedMessage,
        SessionRequest,
    };
    use caudra_agent::types::{AgentEvent, CompactOutcome};
    use caudra_agent::{DoneReason, Envelope};
    use flume::Receiver;
    use test_case::test_case;

    use super::*;
    use crate::commands::COMPACT_COMMAND;
    use crate::outbound::ConnectionId;
    use crate::server::{Hosting, Incoming};
    use crate::test_support::{
        AgentQueue, CANCELLED, FIXTURE_MESSAGE_ID, FIXTURE_SESSION_ID, FRAME_TIMEOUT, PROMPT_ID,
        SECOND_PROMPT_ID, TestServer, assert_turn_of, control_request, web_fixture,
    };
    use crate::translate::META_NAMESPACE;
    use crate::turn::{
        DELIVERY_INTERRUPT, DELIVERY_QUEUE, META_DELIVERY, META_MESSAGE_ID, META_PROMPT_ID,
    };

    const SESSION_PROMPT: &str = "session/prompt";
    const RUNNING: &str = "rename foo to bar";
    const FIRST: &str = "then rename baz";
    const SECOND: &str = "then run the tests";
    const EDITED: &str = "then rename qux";
    const THIRD_PROMPT_ID: i64 = 9;
    const QUEUE_REQUEST_ID: i64 = 20;
    const TURN_RUN: u64 = 1;
    const NEXT_RUN: u64 = 2;
    const END_TURN: &str = "end_turn";
    const QUEUE_REVISION: u64 = 17;
    const NEXT_REVISION: u64 = 19;
    const CONTROLLER: &str = "same display label";
    const FIXTURE_ITEM_ID: u64 = 3;
    const FIXTURE_CONTROLLER_ID: &str = "7YzQx1rB4mLkPq2sVt9wHn";
    const FIXTURE_CONTROLLER: &str = "Browser on this computer";

    fn queued(id: i64, sid: &SessionId, text: &str, delivery: &str) -> Value {
        request(
            id,
            SESSION_PROMPT,
            json!({
                "sessionId": sid,
                "prompt": [{"type": "text", "text": text}],
                "_meta": {META_NAMESPACE: {META_DELIVERY: delivery}},
            }),
        )
    }

    /// A session whose turn, started by [`PROMPT_ID`], runs as [`TURN_RUN`],
    /// with an agent that announces what leaves its queue untaken.
    fn running() -> (TestServer, AgentQueue, EnvelopeSender) {
        let mut test = TestServer::with_session();
        let inputs = AgentQueue::attach(test.session_mut().headless_mut());
        let events = test.pumped();
        inputs.announce_removals(events.clone());
        let sid = test.sid.clone();
        test.server.handle_message(request(
            PROMPT_ID,
            SESSION_PROMPT,
            json!({"sessionId": sid, "prompt": [{"type": "text", "text": RUNNING}]}),
        ));
        inputs.started_turn(&test, &events, TURN_RUN);
        (test, inputs, events)
    }

    fn run_event(run_id: u64, event: AgentEvent) -> Envelope {
        Envelope {
            event,
            run_id,
            subagent: None,
            workflow: None,
            task: None,
        }
    }

    fn done() -> AgentEvent {
        AgentEvent::Done {
            usage: Default::default(),
            num_turns: 1,
            reason: DoneReason::EndTurn,
        }
    }

    /// What reaches the client until every request in `ids` is answered.
    fn until_answered(test: &TestServer, ids: &[i64]) -> Vec<Value> {
        let mut waiting: HashSet<i64> = ids.iter().copied().collect();
        let mut seen = Vec::new();
        while !waiting.is_empty() {
            let frame = test.awaited_message();
            if let Some(id) = frame["id"].as_i64() {
                waiting.remove(&id);
            }
            seen.push(frame);
        }
        seen
    }

    fn lanes(listing: &Value) -> Vec<&str> {
        listing["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["lane"].as_str().unwrap())
            .collect()
    }

    fn changed(frames: &[Value]) -> Vec<&Value> {
        frames
            .iter()
            .filter(|frame| frame["method"] == QUEUE_CHANGED)
            .map(|frame| &frame["params"])
            .collect()
    }

    fn answer(frames: &[Value], id: i64) -> &Value {
        frames.iter().find(|frame| frame["id"] == id).unwrap()
    }

    /// A listing as the web client's fixtures hold it: under the fixture
    /// session, with the ids and revision a run picks at random fixed.
    fn fixed_listing(listing: &Value) -> Value {
        let mut fixed = listing.clone();
        if fixed.get("sessionId").is_some() {
            fixed["sessionId"] = json!(FIXTURE_SESSION_ID);
        }
        fixed["revision"] = json!(QUEUE_REVISION);
        for (id, item) in (FIXTURE_ITEM_ID..).zip(fixed["items"].as_array_mut().unwrap()) {
            item["id"] = json!(id);
            item["messageId"] = json!(FIXTURE_MESSAGE_ID);
            item["controller"] = json!({"id": FIXTURE_CONTROLLER_ID, "label": FIXTURE_CONTROLLER});
        }
        fixed
    }

    /// Checks a mutation's `params` against the web client's fixture `name`,
    /// then readdresses them to `item` at `revision` in the test session.
    fn as_mutation_fixture(
        name: &str,
        mut params: Value,
        sid: &SessionId,
        item: &Value,
        revision: &Value,
    ) -> Value {
        params["sessionId"] = json!(FIXTURE_SESSION_ID);
        params["expectedRevision"] = json!(QUEUE_REVISION);
        if params.get("id").is_some() {
            params["id"] = json!(FIXTURE_ITEM_ID);
        }
        web_fixture(name, &params);
        params["sessionId"] = json!(sid);
        params["expectedRevision"] = revision.clone();
        if params.get("id").is_some() {
            params["id"] = item.clone();
        }
        params
    }

    /// What the web client parses: the prompt it queues, the queue as listed
    /// and as announced, how it changes a waiting prompt, and what a change
    /// returns. A removal answers the prompt `cancelled`.
    #[test]
    fn the_native_queue_speaks_what_the_web_client_reads() {
        let (mut test, _inputs, _events) = running();
        let sid = test.sid.clone();
        let mut sent = queued(SECOND_PROMPT_ID, &sid, FIRST, DELIVERY_QUEUE);
        sent["params"]["sessionId"] = json!(FIXTURE_SESSION_ID);
        sent["params"]["_meta"] = json!({
            META_PROMPT_ID: FIRST,
            META_NAMESPACE: {META_DELIVERY: DELIVERY_QUEUE, META_MESSAGE_ID: FIXTURE_MESSAGE_ID},
        });
        web_fixture("prompt-queued", &sent["params"]);
        sent["params"]["sessionId"] = json!(sid);

        test.server.handle_message(sent);

        let announced = test.awaited_message();
        assert_eq!(announced["method"], QUEUE_CHANGED);
        assert_eq!(lanes(&announced["params"]), [DELIVERY_QUEUE]);
        web_fixture("queue-changed", &fixed_listing(&announced["params"]));
        let list = request(QUEUE_REQUEST_ID, QUEUE_LIST, json!({"sessionId": sid}));
        test.server.handle_message(list.clone());
        web_fixture(
            "queue-list",
            &fixed_listing(&test.awaited_message()["result"]),
        );
        test.server
            .handle_message(queued(THIRD_PROMPT_ID, &sid, SECOND, DELIVERY_QUEUE));
        assert_eq!(test.awaited_message()["method"], QUEUE_CHANGED);
        test.server.handle_message(list);
        let mut listing = test.awaited_message()["result"].clone();
        let item = listing["items"][1]["id"].clone();
        let changes = [
            (
                "queue-edit",
                QUEUE_EDIT,
                json!({"id": 0, "prompt": [{"type": "text", "text": EDITED}]}),
            ),
            ("queue-move", QUEUE_MOVE, json!({"id": 0, "up": true})),
            (
                "queue-admission",
                QUEUE_ADMISSION,
                json!({"id": 0, "admission": "steer"}),
            ),
            (
                "queue-delivery",
                QUEUE_DELIVERY,
                json!({"delivery": "batch"}),
            ),
            ("queue-remove", QUEUE_REMOVE, json!({"id": 0})),
        ];
        for (name, method, params) in changes {
            let params = as_mutation_fixture(name, params, &sid, &item, &listing["revision"]);
            test.server
                .handle_message(request(QUEUE_REQUEST_ID, method, params));
            let removing = method == QUEUE_REMOVE;
            let answered = if removing {
                vec![QUEUE_REQUEST_ID, THIRD_PROMPT_ID]
            } else {
                vec![QUEUE_REQUEST_ID]
            };
            let frames = until_answered(&test, &answered);
            let mutation = &answer(&frames, QUEUE_REQUEST_ID)["result"];
            assert_eq!(mutation["outcome"], json!({"status": "applied"}), "{name}");
            assert!(!changed(&frames).is_empty(), "{name}");
            let items = mutation["queue"]["items"].as_array().unwrap();
            let listed = items.iter().find(|listed| listed["id"] == item);
            if removing {
                assert_eq!(
                    answer(&frames, THIRD_PROMPT_ID)["result"]["stopReason"],
                    CANCELLED
                );
                assert!(listed.is_none());
            } else {
                assert!(listed.is_some(), "{name}");
            }
            if method == QUEUE_ADMISSION {
                assert_eq!(listed.unwrap()["lane"], "steer");
                web_fixture(
                    "queue-mutation",
                    &json!({"outcome": mutation["outcome"], "queue": fixed_listing(&mutation["queue"])}),
                );
            }
            listing = mutation["queue"].clone();
        }
        assert_eq!(owed_prompts(&test), [PROMPT_ID, SECOND_PROMPT_ID]);
    }

    fn owed_prompts(test: &TestServer) -> Vec<i64> {
        locked(&test.session().pending)
            .turns
            .prompts
            .iter()
            .filter_map(|prompt| match prompt.caller.request {
                RequestId::Number(id) => Some(id),
                _ => None,
            })
            .collect()
    }

    /// An interrupt stops the running turn, which answers its prompt, and
    /// waits ahead of every queued prompt for the next run, which answers it.
    #[test]
    fn an_interrupt_stops_the_turn_and_runs_ahead_of_the_queue() {
        let (mut test, inputs, events) = running();
        let armed = test.session().headless().cancels.arm(TURN_RUN);
        let sid = test.sid.clone();
        test.server
            .handle_message(queued(SECOND_PROMPT_ID, &sid, FIRST, DELIVERY_QUEUE));
        test.server
            .handle_message(queued(THIRD_PROMPT_ID, &sid, SECOND, DELIVERY_INTERRUPT));

        assert!(armed.token().is_cancelled(), "the running turn is stopped");
        drop(armed);
        let listed: Vec<_> = (0..2)
            .map(|_| {
                let announced = test.awaited_message();
                assert_eq!(announced["method"], QUEUE_CHANGED);
                announced["params"]["items"].as_array().unwrap().len()
            })
            .collect();
        assert_eq!(listed.iter().max(), Some(&2));
        events.send(run_event(TURN_RUN, done())).unwrap();
        let interrupted = test.awaited_message();
        assert_eq!(interrupted["id"], PROMPT_ID);
        let [started, echo, emptied] = inputs
            .started_turn(&test, &events, NEXT_RUN)
            .try_into()
            .unwrap();
        assert_turn_of(&started, &echo);
        assert_eq!(echo["params"]["update"]["content"]["text"], SECOND);
        assert_eq!(lanes(&emptied["params"]), [DELIVERY_QUEUE]);
        events.send(run_event(NEXT_RUN, done())).unwrap();
        let replaced = test.awaited_message();
        assert_eq!(replaced["id"], THIRD_PROMPT_ID);
        assert_eq!(replaced["result"]["stopReason"], END_TURN);
        assert_eq!(owed_prompts(&test), [SECOND_PROMPT_ID]);
    }

    /// `/compact` sent while a turn runs waits in the queue for its turn, as
    /// the TUI's does, and its compaction's end answers it.
    #[test]
    fn compact_waits_in_the_queue() {
        let (mut test, inputs, events) = running();
        let sid = test.sid.clone();

        test.server.handle_message(queued(
            SECOND_PROMPT_ID,
            &sid,
            &format!("/{COMPACT_COMMAND}"),
            DELIVERY_QUEUE,
        ));

        let announced = test.awaited_message();
        assert_eq!(lanes(&announced["params"]), ["compact"]);
        events.send(run_event(TURN_RUN, done())).unwrap();
        assert_eq!(test.awaited_message()["id"], PROMPT_ID);
        let (id, message_id) = inputs
            .queue
            .sender()
            .entries(|id, item, _| match item {
                QueueItem::Compact { message_id, .. } => Some((id, message_id.unwrap())),
                QueueItem::Message { .. } => None,
            })
            .into_iter()
            .flatten()
            .next()
            .expect("the compaction waits in the queue");
        inputs.queue.sender().remove_id(id);
        for event in [
            AgentEvent::QueueCompactStarted { id, message_id },
            AgentEvent::QueueCompactFinished {
                id,
                message_id,
                outcome: CompactOutcome::Done,
            },
        ] {
            events.send(run_event(NEXT_RUN, event)).unwrap();
        }
        let frames = until_answered(&test, &[SECOND_PROMPT_ID]);
        assert_eq!(
            answer(&frames, SECOND_PROMPT_ID)["result"]["stopReason"],
            END_TURN
        );
        assert!(owed_prompts(&test).is_empty());
    }

    /// A queued prompt edited before its turn shows its new text once a run
    /// takes it in, under the message id it was queued with.
    #[test]
    fn queued_prompt_echo_shows_the_edit_in_a_native_session() {
        let (mut test, inputs, events) = running();
        let sid = test.sid.clone();
        test.server
            .handle_message(queued(SECOND_PROMPT_ID, &sid, FIRST, DELIVERY_QUEUE));
        let listing = test.awaited_message()["params"].clone();
        let item = &listing["items"][0];
        test.server.handle_message(request(
            QUEUE_REQUEST_ID,
            QUEUE_EDIT,
            json!({
                "sessionId": sid,
                "expectedRevision": listing["revision"],
                "id": item["id"],
                "prompt": [{"type": "text", "text": EDITED}],
            }),
        ));
        let frames = until_answered(&test, &[QUEUE_REQUEST_ID]);
        assert_eq!(
            answer(&frames, QUEUE_REQUEST_ID)["result"]["outcome"],
            json!({"status": "applied"})
        );

        events.send(run_event(TURN_RUN, done())).unwrap();
        assert_eq!(test.awaited_message()["id"], PROMPT_ID);
        let [started, echo, _emptied] = inputs
            .started_turn(&test, &events, NEXT_RUN)
            .try_into()
            .unwrap();
        assert_turn_of(&started, &echo);
        assert_eq!(echo["params"]["update"]["content"]["text"], EDITED);
        assert_eq!(echo["params"]["update"]["messageId"], item["messageId"]);
    }

    /// How an edit reaches a queued prompt behind the back of the connection
    /// that queued it.
    #[derive(Clone, Copy)]
    enum EditPath {
        /// As `_caudra/queue/edit` applies it, before its answer comes back.
        Prepared,
        /// As a controller that drafts in the queue, as the TUI does, applies it.
        Drafted,
    }

    fn edit_in_the_queue(test: &TestServer, path: EditPath, id: QueueItemId, revision: u64) {
        let state = test.session();
        let expected_revision = Some(revision);
        let applied = match path {
            EditPath::Prepared => {
                let Ok(Submission::Turn(input)) =
                    state.submission(&[ContentBlock::from(EDITED)], None)
                else {
                    panic!("the edit is a turn's prompt");
                };
                smol::block_on(state.owner.command(|reply| {
                    SessionCommand::Queue(QueueRequest::Edit {
                        id,
                        expected_revision,
                        input,
                        reply,
                    })
                }))
            }
            EditPath::Drafted => {
                let draft = smol::block_on(state.owner.command(|reply| {
                    SessionCommand::Queue(QueueRequest::BeginEdit {
                        id,
                        expected_revision,
                        reply,
                    })
                }));
                assert!(matches!(draft, Ok(Some(_))));
                smol::block_on(state.owner.command(|reply| {
                    SessionCommand::Queue(QueueRequest::FinishEdit {
                        id,
                        expected_revision: None,
                        message: QueuedMessage {
                            text: EDITED.into(),
                            images: Vec::new(),
                            mentions: Vec::new(),
                            commits: Vec::new(),
                            paste_ranges: Vec::new(),
                        },
                        reply,
                    })
                }))
            }
        };
        assert!(matches!(applied, Ok(true)));
    }

    /// A run takes a queued prompt as the last edit left it, though the
    /// connection that queued it never heard of that edit, and its echo
    /// shows what the run took.
    #[test_case(EditPath::Prepared ; "edit_request")]
    #[test_case(EditPath::Drafted ; "drafted_edit")]
    fn a_queued_prompt_echo_shows_what_the_run_took(path: EditPath) {
        let (mut test, inputs, events) = running();
        let sid = test.sid.clone();
        test.server
            .handle_message(queued(SECOND_PROMPT_ID, &sid, FIRST, DELIVERY_QUEUE));
        let listing = test.awaited_message()["params"].clone();
        let item = &listing["items"][0];
        let id = serde_json::from_value(item["id"].clone()).unwrap();
        edit_in_the_queue(&test, path, id, listing["revision"].as_u64().unwrap());

        events.send(run_event(TURN_RUN, done())).unwrap();
        assert_eq!(test.awaited_message()["id"], PROMPT_ID);
        let [started, echo, _emptied] = inputs
            .started_turn(&test, &events, NEXT_RUN)
            .try_into()
            .unwrap();
        assert_turn_of(&started, &echo);
        assert_eq!(echo["params"]["update"]["content"]["text"], EDITED);
        assert_eq!(echo["params"]["update"]["messageId"], item["messageId"]);
    }

    /// An edit sent against the queue as it stood before a run took the
    /// prompt is refused as stale, and the echo shows the prompt as the run
    /// took it.
    #[test]
    fn an_edit_the_run_took_the_prompt_before_is_refused_as_stale() {
        let (mut test, inputs, events) = running();
        let sid = test.sid.clone();
        test.server
            .handle_message(queued(SECOND_PROMPT_ID, &sid, FIRST, DELIVERY_QUEUE));
        let listing = test.awaited_message()["params"].clone();
        events.send(run_event(TURN_RUN, done())).unwrap();
        assert_eq!(test.awaited_message()["id"], PROMPT_ID);
        let [started, echo, emptied] = inputs
            .started_turn(&test, &events, NEXT_RUN)
            .try_into()
            .unwrap();
        assert_turn_of(&started, &echo);
        assert_eq!(echo["params"]["update"]["content"]["text"], FIRST);

        test.server.handle_message(request(
            QUEUE_REQUEST_ID,
            QUEUE_EDIT,
            json!({
                "sessionId": sid,
                "expectedRevision": listing["revision"],
                "id": listing["items"][0]["id"],
                "prompt": [{"type": "text", "text": EDITED}],
            }),
        ));

        let answered = test.awaited_message();
        assert_eq!(answered["id"], QUEUE_REQUEST_ID);
        assert_eq!(
            answered["result"]["outcome"],
            json!({
                "status": "stale",
                "expectedRevision": listing["revision"],
                "actualRevision": emptied["params"]["revision"],
            })
        );
        assert_eq!(answered["result"]["queue"]["items"], json!([]));
    }

    /// A queued prompt is the session's: the connection that queued it
    /// leaving, as a reloading browser tab does, leaves it waiting for every
    /// other connection to list and for the next run to take.
    #[test]
    fn a_queued_prompt_outlives_the_connection_that_queued_it() {
        let (mut test, inputs, events) = running();
        test.server.hosting = Hosting::Shared { budget: usize::MAX };
        let (other, other_frames) = test.connect();
        let outbound = test.server.reach(other).unwrap().clone();
        test.session().outbound.join(&outbound);
        let sid = test.sid.clone();
        test.server
            .handle_message(queued(SECOND_PROMPT_ID, &sid, FIRST, DELIVERY_QUEUE));
        assert_eq!(test.awaited_message()["method"], QUEUE_CHANGED);

        assert!(
            test.server
                .handle_incoming(Incoming::Disconnected(ConnectionId::TEST))
                .is_continue()
        );
        test.server.server.handle_message(
            other,
            request(QUEUE_REQUEST_ID, QUEUE_LIST, json!({"sessionId": sid})),
        );

        let listing = loop {
            let frame = other_frames.recv_timeout(FRAME_TIMEOUT).unwrap().message();
            if frame["id"] == QUEUE_REQUEST_ID {
                break frame["result"].clone();
            }
        };
        assert_eq!(lanes(&listing), [DELIVERY_QUEUE]);
        assert_eq!(owed_prompts(&test), [PROMPT_ID, SECOND_PROMPT_ID]);
        events.send(run_event(TURN_RUN, done())).unwrap();
        assert_eq!(inputs.start_turn(&events, NEXT_RUN).message, FIRST);
    }

    fn native_listing() -> QueueListing {
        QueueListing {
            revision: NEXT_REVISION,
            delivery: Default::default(),
            entries: [
                QueueLane::Submitted,
                QueueLane::Queue,
                QueueLane::Steer,
                QueueLane::Interrupt,
                QueueLane::Held,
                QueueLane::Compact,
            ]
            .into_iter()
            .map(|lane| QueueEntrySnapshot {
                id: QueueItemId::new(),
                message_id: Some(CaudraId::generate()),
                lane,
                controller: Some(Controller {
                    id: CaudraId::generate(),
                    label: CONTROLLER.into(),
                }),
                summary: FIRST.into(),
                editing: true,
            })
            .collect(),
        }
    }

    fn answer_listing(requests: &Receiver<SessionRequest>, listing: QueueListing) {
        let SessionRequest::Command(SessionCommand::Queue(QueueRequest::List { reply })) =
            control_request(requests)
        else {
            panic!("expected the native queue listing");
        };
        reply.send(Ok(listing));
    }

    #[test]
    fn adopted_listing_uses_the_owner_revision_and_every_lane() {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        test.server.handle_message(request(
            QUEUE_REQUEST_ID,
            QUEUE_LIST,
            json!({"sessionId": test.sid}),
        ));
        let listing = native_listing();
        let ids: Vec<_> = listing
            .entries
            .iter()
            .map(|entry| json!(entry.id))
            .collect();
        let controllers: Vec<_> = listing
            .entries
            .iter()
            .map(|entry| json!(entry.controller.as_ref().unwrap().id))
            .collect();
        answer_listing(&requests, listing);
        let result = test.awaited_message()["result"].clone();
        assert_eq!(result["revision"], NEXT_REVISION);
        let items = result["items"].as_array().unwrap();
        let lanes = [
            "submitted",
            "queue",
            "steer",
            "interrupt",
            "held",
            "compact",
        ];
        assert_eq!(items.len(), lanes.len());
        for (((item, lane), id), controller) in items.iter().zip(lanes).zip(ids).zip(controllers) {
            assert_eq!(item["id"], id);
            assert_eq!(item["lane"], lane);
            assert_eq!(item["controller"]["id"], controller);
            assert_eq!(item["controller"]["label"], CONTROLLER);
            assert_eq!(item["summary"], FIRST);
            assert_eq!(item["editing"], true);
        }
        assert_ne!(items[0]["controller"]["id"], items[1]["controller"]["id"]);
    }

    #[test_case(QUEUE_EDIT, true; "edit_stale")]
    #[test_case(QUEUE_MOVE, true; "move_stale")]
    #[test_case(QUEUE_REMOVE, true; "remove_stale")]
    #[test_case(QUEUE_ADMISSION, true; "admission_stale")]
    #[test_case(QUEUE_EDIT, false; "edit_applied")]
    #[test_case(QUEUE_MOVE, false; "move_applied")]
    #[test_case(QUEUE_REMOVE, false; "remove_applied")]
    #[test_case(QUEUE_ADMISSION, false; "admission_applied")]
    fn adopted_queue_mutations_use_the_client_revision_and_return_the_current_view(
        method: &str,
        stale: bool,
    ) {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        let id = QueueItemId::new();
        test.server.handle_message(request(
            QUEUE_REQUEST_ID,
            method,
            json!({
                "sessionId": test.sid, "id": id, "expectedRevision": QUEUE_REVISION,
                "prompt": [{"type": "text", "text": EDITED}], "up": false, "admission": "interrupt",
            }),
        ));
        let SessionRequest::Command(SessionCommand::Queue(command)) = control_request(&requests)
        else {
            panic!("expected native queue mutation");
        };
        assert_eq!(command.expected_revision(), Some(QUEUE_REVISION));
        let changed = if stale {
            Err(ControlError::StaleQueue {
                expected: QUEUE_REVISION,
                actual: NEXT_REVISION,
            })
        } else {
            Ok(true)
        };
        assert!(requests.is_empty());
        let target = match (method, command) {
            (
                QUEUE_EDIT,
                QueueRequest::Edit {
                    id, input, reply, ..
                },
            ) => {
                assert_eq!(input.message, EDITED);
                reply.send(changed);
                id
            }
            (QUEUE_MOVE, QueueRequest::Move { id, up, reply, .. }) => {
                assert!(!up);
                reply.send(changed);
                id
            }
            (QUEUE_REMOVE, QueueRequest::Remove { id, reply, .. }) => {
                reply.send(changed.map(|_| {
                    Some(QueueRemoval {
                        id,
                        message_id: None,
                    })
                }));
                id
            }
            (
                QUEUE_ADMISSION,
                QueueRequest::SetAdmission {
                    id,
                    admission,
                    reply,
                    ..
                },
            ) => {
                assert_eq!(admission, PromptAdmission::Interrupt);
                reply.send(changed);
                id
            }
            _ => panic!("wrong native queue mutation"),
        };
        assert_eq!(target, id);
        let listing = native_listing();
        let returned_id = listing.entries[0].id;
        let returned_count = listing.entries.len();
        answer_listing(&requests, listing);
        let response = if stale {
            test.awaited_message()
        } else {
            let changed = test.awaited_message();
            assert_eq!(changed["method"], QUEUE_CHANGED);
            assert_eq!(changed["params"]["revision"], NEXT_REVISION);
            test.awaited_message()
        };
        assert!(response.get("error").is_none());
        assert_eq!(response["id"], QUEUE_REQUEST_ID);
        assert_eq!(
            response["result"]["outcome"],
            if stale {
                json!({"status": "stale", "expectedRevision": QUEUE_REVISION, "actualRevision": NEXT_REVISION})
            } else {
                json!({"status": "applied"})
            }
        );
        assert_eq!(response["result"]["queue"]["revision"], NEXT_REVISION);
        assert_eq!(
            response["result"]["queue"]["items"]
                .as_array()
                .unwrap()
                .len(),
            returned_count
        );
        assert_eq!(
            response["result"]["queue"]["items"][0]["id"],
            json!(returned_id)
        );
        assert!(requests.is_empty());
    }

    #[test]
    fn an_edited_owner_entry_returns_a_typed_refusal_with_the_current_view() {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        let mut listing = native_listing();
        let entry = listing
            .entries
            .iter_mut()
            .find(|entry| entry.lane == QueueLane::Held)
            .unwrap();
        let id = entry.id;
        entry.editing = true;
        test.server.handle_message(request(
            QUEUE_REQUEST_ID,
            QUEUE_REMOVE,
            json!({
                "sessionId": test.sid, "id": id, "expectedRevision": NEXT_REVISION,
            }),
        ));
        let command = control_request(&requests);
        assert!(
            matches!(&command, SessionRequest::Command(SessionCommand::Queue(QueueRequest::Remove { id: target, .. })) if *target == id)
        );
        command.reject(ControlError::QueueEditing { id });
        answer_listing(&requests, listing);
        let response = test.awaited_message();
        assert!(response.get("error").is_none());
        assert_eq!(
            response["result"]["outcome"],
            json!({"status": "notApplied", "reason": "beingEdited", "id": id})
        );
        let entry = response["result"]["queue"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["id"] == json!(id))
            .unwrap();
        assert_eq!(entry["editing"], true);
        assert_eq!(entry["lane"], "held");
        assert!(test.frames.drain().next().is_none());
    }

    #[test_case(QUEUE_EDIT; "edit")]
    #[test_case(QUEUE_MOVE; "move")]
    #[test_case(QUEUE_REMOVE; "remove")]
    #[test_case(QUEUE_ADMISSION; "admission")]
    fn adopted_queue_mutations_require_a_revision(method: &str) {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        test.server.handle_message(request(QUEUE_REQUEST_ID, method, json!({
            "sessionId": test.sid, "id": QueueItemId::new(), "prompt": [{"type": "text", "text": EDITED}], "up": false, "admission": "queue",
        })));
        assert_eq!(
            test.next_message()["error"]["code"],
            i32::from(ErrorCode::InvalidParams)
        );
        assert!(requests.is_empty());
    }

    fn request(id: i64, method: &str, params: Value) -> Value {
        json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
    }
}
