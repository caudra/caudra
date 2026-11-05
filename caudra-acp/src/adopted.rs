use std::sync::Arc;

use agent_client_protocol_schema::v1::{Error as AcpError, StopReason};
use caudra_agent::session::control::{
    CancelOutcome, CancelTarget, ControlError, QueueRequest, QueueWithdrawal, SessionCommand,
};
use caudra_storage::id::CaudraId;
use flume::Receiver;
use serde_json::json;
use tracing::warn;

use crate::dispatch::ext_response;
use crate::errors::control_error;
use crate::locked;
use crate::outbound::{Caller, ConnectionId, Outbound};
use crate::session::SessionState;
use crate::translate::META_NAMESPACE;

/// Asks the owner to take `controller`'s prompts out of its queue. Each
/// leaves it announced, which answers it.
fn withdraw(
    state: &SessionState,
    controller: CaudraId,
) -> impl Future<Output = Result<QueueWithdrawal, ControlError>> + Send + use<> {
    state.owner.command(move |reply| {
        SessionCommand::Queue(QueueRequest::WithdrawController { controller, reply })
    })
}

/// Cancels the owner's run `run_id` names, or its current one. A cancel of
/// the current run takes the prompts `connection` queued out first.
pub(crate) fn cancel(
    state: &SessionState,
    connection: ConnectionId,
    run_id: Option<u64>,
    caller: Option<Caller>,
) {
    let controller = run_id
        .is_none()
        .then(|| {
            let mut pending = locked(&state.pending);
            pending.turns.end_retry(
                |retry| retry.connection == connection,
                &state.outbound,
                &Ok(StopReason::Cancelled),
            );
            pending.turns.waiting_controller(connection)
        })
        .flatten();
    let withdrawal = controller.map(|controller| withdraw(state, controller));
    let target = run_id.map_or(CancelTarget::Current, CancelTarget::Run);
    let cancellation = state
        .owner
        .command(move |reply| SessionCommand::CancelRun { target, reply });
    let outbound = state.outbound.clone();
    state.owner.dispatch(async move {
        let result = async {
            if let Some(withdrawal) = withdrawal {
                withdrawal.await?;
            }
            cancellation.await
        }
        .await;
        reply_cancel(&outbound, caller, result.map_err(control_error));
    });
}

/// Forgets `connection`, answering its retry `cancelled` and taking its
/// prompts out of the queue.
pub(crate) fn detach(state: &SessionState, connection: ConnectionId) {
    let controller = {
        let mut pending = locked(&state.pending);
        pending.turns.end_retry(
            |retry| retry.connection == connection,
            &state.outbound,
            &Ok(StopReason::Cancelled),
        );
        let waiting = pending.turns.waiting_controller(connection);
        pending.turns.forget_controller(connection);
        waiting
    };
    let Some(controller) = controller else {
        return;
    };
    let withdrawal = withdraw(state, controller);
    state.owner.dispatch(async move {
        if let Err(error) = withdrawal.await {
            warn!(%connection, %error, "detached controller prompts could not be withdrawn");
        }
    });
}

/// Takes every controller's prompts out of the owner's queue, answering
/// each `cancelled` here, since the session stops before its events could.
pub(crate) fn withdraw_all(state: &SessionState) -> Receiver<()> {
    let withdrawals: Vec<_> = locked(&state.pending)
        .turns
        .take_controllers()
        .into_iter()
        .map(|controller| withdraw(state, controller.id))
        .collect();
    let pending = Arc::clone(&state.pending);
    let outbound = state.outbound.clone();
    let (done, completed) = flume::bounded(1);
    state.owner.dispatch(async move {
        for withdrawal in withdrawals {
            match withdrawal.await {
                Ok(withdrawal) => {
                    let mut pending = locked(&pending);
                    for message_id in withdrawal.removed.iter().filter_map(|item| item.message_id) {
                        pending.turns.withdrawn(message_id, &outbound);
                    }
                }
                Err(error) => {
                    warn!(%error, "withdrawn ACP session left controller prompts pending")
                }
            }
        }
        let _ = done.send(());
    });
    completed
}

pub(crate) fn reply_cancel(
    outbound: &Outbound,
    caller: Option<Caller>,
    result: Result<CancelOutcome, AcpError>,
) {
    let Some(caller) = caller else {
        if let Err(error) = result {
            warn!(message = %error.message, "session cancellation was refused");
        }
        return;
    };
    outbound.reply(
        caller,
        result.and_then(|outcome| {
            let detail = match outcome {
                CancelOutcome::Cancelled { run_id } => {
                    json!({"status": "cancelled", "runId": run_id})
                }
                CancelOutcome::Stale { current } => {
                    json!({"status": "stale", "currentRunId": current})
                }
                CancelOutcome::NotIssued => json!({"status": "notIssued"}),
                CancelOutcome::Idle => json!({"status": "idle"}),
            };
            ext_response(&json!({"_meta": {META_NAMESPACE: {"cancel": detail}}}))
        }),
    );
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use agent_client_protocol_schema::v1::{
        ContentBlock, ContentChunk, RequestId, SessionId, SessionUpdate, TextContent,
    };
    use caudra_agent::session::control::{
        ControlReply, QueueAdmission, QueueListing, QueuePrompt, QueueReceipt, QueueRemoval,
        QueueWithdrawal, SessionRequest,
    };
    use caudra_agent::types::CompactOutcome;
    use caudra_agent::{AgentEvent, Envelope, History, Message, QueueItemId};
    use serde_json::Value;
    use test_case::test_case;

    use caudra_agent::session::SessionSnapshot;
    use caudra_agent::session::control::{Controller, QueueOutcome};

    use super::{
        CancelOutcome, CancelTarget, ControlError, META_NAMESPACE, QueueRequest, SessionCommand,
        locked,
    };
    use crate::commands::COMPACT_COMMAND;
    use crate::dispatch::{SESSION_CANCEL, SESSION_CANCEL_FENCED, SESSION_LOAD};
    use crate::errors::SESSION_ENDED;
    use crate::lifecycle::META_CWD;
    use crate::outbound::{BOUNDARY_METHOD, ConnectionId, Frame};
    use crate::owner::Owner;
    use crate::prompt_queue::{QUEUE_CHANGED, QUEUE_REMOVE};
    use crate::rename::SESSION_RENAME;
    use crate::rewind::SESSION_REWIND;
    use crate::server::{Hosting, Incoming};
    use crate::tasks::TASK_GUIDE;
    use crate::test_support::{
        FRAME_TIMEOUT, PROMPT_ID, SECOND_PROMPT_ID, TestServer, assert_turn_of, control_request,
        no_server, project_dir,
    };
    use caudra_storage::id::CaudraId;
    use flume::Receiver;
    use serde_json::json;

    const PROMPT: &str = "keep this prompt";
    const CANCEL_ID: i64 = 81;
    const RUN: u64 = 7;
    const NEXT_RUN: u64 = 8;
    const TITLE_ID: i64 = 82;
    const REWIND_ID: i64 = 83;
    const GUIDE_ID: i64 = 84;
    const TASK: &str = "task-7";
    const EDITED: &str = "the owner edited this prompt";
    const QUEUE_REVISION: u64 = 17;
    const COMPACT_ID: i64 = 85;
    const COMPACT_FAILED: &str = "compaction provider failed";
    const END_TURN: &str = "end_turn";
    const CANCELLED: &str = "cancelled";
    const MOVED_TO: &str = "/project/main";
    const OVERFLOWED_LOAD_ID: i64 = 86;
    const RELOAD_ID: i64 = 87;
    const OTHER_RELOAD_ID: i64 = 88;
    /// A connection's budget, which one chunk this long overflows.
    const OVERFLOW_BUDGET: usize = 4096;
    const OWNER_ANNOUNCES_REMOVALS: &str =
        "a withdrawn prompt is answered once its owner announces the removal";

    /// The owner's queue carries a waiting prompt over a boundary, so only
    /// the prompt whose run the boundary ended is answered, after the
    /// boundary notice, and a receipt arriving late keeps a waiting one.
    #[test_case(false; "waiting_prompt_carries_over")]
    #[test_case(true; "running_prompt_ends")]
    fn a_boundary_ends_only_the_prompt_whose_run_it_ended(running: bool) {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        let pump = test.session_mut().event_pump(no_server(), None);
        let message_id = CaudraId::generate();
        test.server.handle_message(
            json!({"id": PROMPT_ID, "method": "session/prompt", "params": {
                "sessionId": test.sid, "prompt": [{"type": "text", "text": PROMPT}],
                "_meta": {"caudra": {"messageId": message_id}}
            }}),
        );
        let SessionRequest::Command(SessionCommand::Queue(QueueRequest::Submit { reply, .. })) =
            control_request(&requests)
        else {
            panic!("expected owner prompt admission");
        };
        let events = test.session().owner.events().clone();
        let admission = events.with_sequence(|sequence| QueueAdmission {
            sequence,
            outcome: QueueOutcome::Queued(QueueReceipt {
                id: QueueItemId::new(),
                position: 1,
            }),
        });
        if running {
            events
                .publish(Envelope {
                    event: AgentEvent::UserExchangeAdmitted {
                        group_id: message_id,
                    },
                    run_id: RUN - 1,
                    subagent: None,
                    workflow: None,
                    task: None,
                })
                .unwrap();
        }
        events.reset(events.snapshot().session_id, RUN, QUEUE_REVISION);
        pump.spawn();
        reply.send(Ok(admission));
        while test.awaited_message()["method"] != BOUNDARY_METHOD {}
        if running {
            let result = response(&mut test, PROMPT_ID);
            assert_eq!(result["error"]["message"], SESSION_ENDED);
        } else {
            settled(&test);
            assert!(test.frames.drain().next().is_none());
        }
        let pending = locked(&test.session().pending);
        assert_eq!(pending.turns.prompts.len(), usize::from(!running));
    }

    /// A boundary its owner moved the session at, by `/cd` or a worktree
    /// removal's move, names where it works now in the one notice each
    /// attached client gets, and the session's slot follows it.
    #[test_case(Some(MOVED_TO); "moved")]
    #[test_case(None; "stayed")]
    fn a_boundary_that_moved_the_session_tells_every_client_where_it_works(moved: Option<&str>) {
        let mut test = TestServer::with_session();
        test.adopt_session_control();
        let (other, other_frames) = test.connect();
        assert!(
            test.session()
                .outbound
                .join(&test.server.connections[&other].outbound)
                .is_empty()
        );
        let server = test.server.events.clone();
        let pump = test.session_mut().event_pump(server, None);
        let events = test.session().owner.events().clone();
        events.reset_with(
            events.snapshot().session_id,
            NEXT_RUN,
            QUEUE_REVISION,
            moved.map(PathBuf::from),
            || {},
        );
        pump.spawn();
        let boundary = test.awaited_message();
        let other_boundary = other_frames.recv_timeout(FRAME_TIMEOUT).unwrap().message();
        if moved.is_some() {
            test.settle_next();
        }
        settled(&test);

        for notice in [&boundary, &other_boundary] {
            assert_eq!(notice["method"], BOUNDARY_METHOD);
            assert_eq!(notice["params"].get("cwd").and_then(Value::as_str), moved);
        }
        assert!(test.frames.drain().next().is_none());
        assert!(other_frames.drain().next().is_none());
        assert_eq!(
            test.session().cwd,
            moved.map(PathBuf::from).unwrap_or_default()
        );
    }

    /// How a controller still owes a load when the session moves.
    enum Unread {
        /// Its load fell behind the live session and was refused.
        Overflow,
        /// A revert's notice reached it and the other controller reloaded.
        Revert,
    }

    /// A controller with a boundary still unread hears no second notice of a
    /// move, and the load it owes names where the session works now, even
    /// before the server heard of the move, while the controller that
    /// reloaded is told in the move's own notice.
    #[test_case(Unread::Overflow; "overflowed_load")]
    #[test_case(Unread::Revert; "unread_revert")]
    fn a_controller_that_missed_a_move_reloads_where_the_session_works(unread: Unread) {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        test.session_mut().cwd = PathBuf::from(project_dir());
        let (other, other_frames) = test.connect_within(OVERFLOW_BUDGET);
        assert!(
            test.session()
                .outbound
                .join(&test.server.connections[&other].outbound)
                .is_empty()
        );
        test.session_mut().event_pump(no_server(), None).spawn();
        let events = test.session().owner.events().clone();
        let SessionSnapshot {
            session_id,
            history_revision,
            ..
        } = events.snapshot();
        let sid = test.sid.clone();
        match unread {
            Unread::Overflow => {
                test.server
                    .server
                    .handle_message(other, load(OVERFLOWED_LOAD_ID, &sid));
                let reply = queue_listing(&requests);
                let outbound = test.session().outbound.clone();
                outbound.event_sequence(&sid, events.snapshot().sequence + 1);
                outbound.run_update(&sid, Some(RUN), overflowing_chunk(), None, None);
                reply.send(Ok(empty_queue()));
                test.settle_next();
                let refused = answered(&other_frames, OVERFLOWED_LOAD_ID);
                assert!(refused.get("error").is_some(), "{refused}");
            }
            Unread::Revert => {
                events.reset(session_id, RUN, history_revision);
                assert_eq!(
                    other_frames.recv_timeout(FRAME_TIMEOUT).unwrap().message()["method"],
                    BOUNDARY_METHOD
                );
                let frames = test.frames.clone();
                let loaded =
                    live_load(&mut test, &requests, ConnectionId::TEST, &frames, RELOAD_ID);
                assert_eq!(
                    loaded["result"]["_meta"][META_NAMESPACE][META_CWD],
                    project_dir()
                );
            }
        }

        events.reset_with(
            session_id,
            NEXT_RUN,
            history_revision,
            Some(PathBuf::from(MOVED_TO)),
            || {},
        );
        let told = loop {
            let frame = test.awaited_message();
            if frame["method"] == BOUNDARY_METHOD {
                break frame;
            }
        };
        let missed: Vec<_> = other_frames.drain().map(|frame| frame.message()).collect();
        let reloaded = live_load(&mut test, &requests, other, &other_frames, OTHER_RELOAD_ID);

        assert_eq!(told["params"]["cwd"], MOVED_TO);
        assert!(
            missed
                .iter()
                .all(|frame| frame["method"] != BOUNDARY_METHOD),
            "{missed:?}"
        );
        assert_eq!(
            reloaded["result"]["_meta"][META_NAMESPACE][META_CWD],
            MOVED_TO
        );
        assert_eq!(test.session().cwd, PathBuf::from(MOVED_TO));
    }

    fn load(id: i64, sid: &SessionId) -> Value {
        json!({"jsonrpc": "2.0", "id": id, "method": SESSION_LOAD,
            "params": {"sessionId": sid, "cwd": project_dir(), "mcpServers": []}})
    }

    fn queue_listing(requests: &Receiver<SessionRequest>) -> ControlReply<QueueListing> {
        let SessionRequest::Command(SessionCommand::Queue(QueueRequest::List { reply })) =
            control_request(requests)
        else {
            panic!("expected the owner's queue in the live load");
        };
        reply
    }

    fn empty_queue() -> QueueListing {
        QueueListing {
            revision: QUEUE_REVISION,
            delivery: Default::default(),
            entries: Vec::new(),
        }
    }

    fn overflowing_chunk() -> SessionUpdate {
        SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(TextContent::new(
            "x".repeat(OVERFLOW_BUDGET),
        ))))
    }

    /// Loads the session on `connection` over an empty owner queue and
    /// returns the answer.
    fn live_load(
        test: &mut TestServer,
        requests: &Receiver<SessionRequest>,
        connection: ConnectionId,
        frames: &Receiver<Frame>,
        id: i64,
    ) -> Value {
        let request = load(id, &test.sid);
        test.server.server.handle_message(connection, request);
        queue_listing(requests).send(Ok(empty_queue()));
        test.settle_next();
        answered(frames, id)
    }

    fn answered(frames: &Receiver<Frame>, id: i64) -> Value {
        loop {
            let frame = frames.recv_timeout(FRAME_TIMEOUT).unwrap().message();
            if frame["id"] == id {
                return frame;
            }
        }
    }

    fn accepted_compact(
        test: &mut TestServer,
        requests: &Receiver<SessionRequest>,
    ) -> (Controller, QueueItemId, CaudraId) {
        let message_id = CaudraId::generate();
        test.server.handle_message(json!({"id": COMPACT_ID, "method": "session/prompt", "params": {
            "sessionId": test.sid, "prompt": [{"type": "text", "text": format!("/{COMPACT_COMMAND}")}],
            "_meta": {"caudra": {"messageId": message_id}}
        }}));
        let SessionRequest::Command(SessionCommand::Queue(QueueRequest::Compact {
            message_id: actual,
            controller,
            reply,
        })) = control_request(requests)
        else {
            panic!("expected identified compact admission");
        };
        assert_eq!(actual, message_id);
        let id = QueueItemId::new();
        test.session().owner.events().with_sequence(|sequence| {
            reply.send(Ok(QueueAdmission {
                outcome: QueueOutcome::Queued(QueueReceipt { id, position: 0 }),
                sequence,
            }))
        });
        settled(test);
        assert!(test.frames.drain().next().is_none());
        (controller, id, message_id)
    }

    fn publish(test: &TestServer, event: AgentEvent) {
        test.session()
            .owner
            .events()
            .publish(Envelope {
                event,
                run_id: RUN,
                subagent: None,
                workflow: None,
                task: None,
            })
            .unwrap();
    }

    fn response(test: &mut TestServer, id: i64) -> Value {
        loop {
            let frame = test.awaited_message();
            if frame["id"] == id {
                return frame;
            }
        }
    }

    #[test_case(false; "compact_finishes_first")]
    #[test_case(true; "prompt_finishes_first")]
    fn compact_and_prompt_sharing_a_run_settle_only_on_their_own_completion(prompt_first: bool) {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        let (_, compact_id, compact_message) = accepted_compact(&mut test, &requests);
        let (_, prompt_id, prompt_message) =
            accepted_prompt(&mut test, &requests, ConnectionId::TEST, PROMPT_ID, false);
        test.session_mut().start_pump(no_server(), None);
        publish(
            &test,
            AgentEvent::QueueItemConsumed {
                id: prompt_id,
                message_id: Some(prompt_message),
                text: PROMPT.into(),
                images: Vec::new(),
            },
        );
        publish(
            &test,
            AgentEvent::QueueCompactStarted {
                id: compact_id,
                message_id: compact_message,
            },
        );
        let done = AgentEvent::Done {
            usage: Default::default(),
            num_turns: 1,
            reason: caudra_agent::DoneReason::EndTurn,
        };
        let completed = AgentEvent::QueueCompactFinished {
            id: compact_id,
            message_id: compact_message,
            outcome: CompactOutcome::Done,
        };
        let (first, first_id, second, second_id, remaining) = if prompt_first {
            (done, PROMPT_ID, completed, COMPACT_ID, compact_message)
        } else {
            (completed, COMPACT_ID, done, PROMPT_ID, prompt_message)
        };
        publish(&test, first);
        assert_eq!(
            response(&mut test, first_id)["result"]["stopReason"],
            END_TURN
        );
        assert_eq!(
            locked(&test.session().pending)
                .turns
                .prompts
                .iter()
                .map(|prompt| prompt.group)
                .collect::<Vec<_>>(),
            vec![remaining]
        );
        publish(&test, second);
        assert_eq!(
            response(&mut test, second_id)["result"]["stopReason"],
            END_TURN
        );
        assert!(locked(&test.session().pending).turns.prompts.is_empty());
    }

    #[test_case(CompactOutcome::Failed { reason: COMPACT_FAILED.into() }; "failed")]
    #[test_case(CompactOutcome::Cancelled; "cancelled")]
    fn compact_completion_preserves_failure_and_cancellation(outcome: CompactOutcome) {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        let (_, id, message_id) = accepted_compact(&mut test, &requests);
        test.session_mut().start_pump(no_server(), None);
        publish(&test, AgentEvent::QueueCompactStarted { id, message_id });
        publish(
            &test,
            AgentEvent::QueueCompactFinished {
                id,
                message_id,
                outcome: outcome.clone(),
            },
        );
        let result = response(&mut test, COMPACT_ID);
        match outcome {
            CompactOutcome::Failed { reason } => assert!(
                result["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains(&reason)
            ),
            CompactOutcome::Cancelled => assert_eq!(result["result"]["stopReason"], CANCELLED),
            CompactOutcome::Done => unreachable!(),
        }
    }

    #[test_case(false; "cancel")]
    #[test_case(true; "detach")]
    fn compact_can_be_withdrawn_before_claim_without_blocking_owner_operations(detach: bool) {
        let mut test = TestServer::with_session();
        test.server.hosting = Hosting::Shared { budget: usize::MAX };
        let requests = test.adopt_session_control();
        let (controller, id, message_id) = accepted_compact(&mut test, &requests);
        test.session_mut().start_pump(no_server(), None);
        if detach {
            assert!(
                test.server
                    .handle_incoming(Incoming::Disconnected(ConnectionId::TEST))
                    .is_continue()
            );
        } else {
            cancel(&mut test, None);
        }
        let SessionRequest::Command(SessionCommand::Queue(QueueRequest::WithdrawController {
            controller: actual,
            reply,
        })) = control_request(&requests)
        else {
            panic!("expected compact controller withdrawal");
        };
        assert_eq!(actual, controller.id);
        reply.send(Ok(QueueWithdrawal {
            revision: QUEUE_REVISION,
            removed: vec![QueueRemoval {
                id,
                message_id: Some(message_id),
            }],
        }));
        if !detach {
            let SessionRequest::Command(SessionCommand::CancelRun { reply, .. }) =
                control_request(&requests)
            else {
                panic!("expected cancellation after compact withdrawal");
            };
            reply.send(Ok(CancelOutcome::Idle));
            assert!(response(&mut test, CANCEL_ID).get("error").is_none());
        }
        settled(&test);
        assert_eq!(
            locked(&test.session().pending).turns.prompts.len(),
            1,
            "{OWNER_ANNOUNCES_REMOVALS}"
        );
        publish(
            &test,
            AgentEvent::QueueItemRemoved {
                id,
                message_id: Some(message_id),
            },
        );
        if !detach {
            assert_eq!(
                response(&mut test, COMPACT_ID)["result"]["stopReason"],
                CANCELLED
            );
        }
    }

    #[test]
    fn removing_an_adopted_queue_item_resolves_its_owed_prompt() {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        let (_, item, message_id) =
            accepted_prompt(&mut test, &requests, ConnectionId::TEST, PROMPT_ID, false);
        test.session_mut().start_pump(no_server(), None);
        test.server.handle_message(json!({"id": CANCEL_ID, "method": QUEUE_REMOVE, "params": {"sessionId": test.sid, "id": item, "expectedRevision": QUEUE_REVISION}}));
        let SessionRequest::Command(SessionCommand::Queue(QueueRequest::Remove {
            id,
            expected_revision,
            reply,
        })) = control_request(&requests)
        else {
            panic!("expected queue removal");
        };
        assert_eq!(id, item);
        assert_eq!(expected_revision, Some(QUEUE_REVISION));
        reply.send(Ok(Some(QueueRemoval {
            id: item,
            message_id: Some(message_id),
        })));
        let SessionRequest::Command(SessionCommand::Queue(QueueRequest::List { reply })) =
            control_request(&requests)
        else {
            panic!("expected the current queue view");
        };
        reply.send(Ok(QueueListing {
            revision: QUEUE_REVISION + 1,
            delivery: Default::default(),
            entries: Vec::new(),
        }));
        assert_eq!(test.awaited_message()["params"]["items"], json!([]));
        let result = test.awaited_message();
        assert_eq!(result["id"], CANCEL_ID);
        assert_eq!(result["result"]["outcome"]["status"], "applied");
        assert!(requests.is_empty());
        publish(
            &test,
            AgentEvent::QueueItemRemoved {
                id: item,
                message_id: Some(message_id),
            },
        );
        let cancelled = test.awaited_message();
        assert_eq!(cancelled["id"], PROMPT_ID);
        assert_eq!(cancelled["result"]["stopReason"], CANCELLED);
        assert!(locked(&test.session().pending).turns.prompts.is_empty());
    }

    #[test]
    fn queued_prompt_echo_uses_admitted_history_after_an_owner_edit() {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        let (controller, _, _) =
            accepted_prompt(&mut test, &requests, ConnectionId::TEST, PROMPT_ID, false);
        let Owner::Adopted {
            resources, events, ..
        } = &test.session().owner
        else {
            unreachable!()
        };
        let mut history =
            History::default().with_mirror(Arc::clone(&resources.live.load().history));
        let group = locked(&test.session().pending).turns.prompts[0].group;
        let events = events.clone();
        history.push_in(Message::user(EDITED.into()), group);
        test.session_mut().start_pump(no_server(), None);
        events
            .publish(Envelope {
                event: AgentEvent::UserExchangeAdmitted { group_id: group },
                run_id: RUN,
                subagent: None,
                workflow: None,
                task: None,
            })
            .unwrap();
        let started = test.awaited_message();
        let echo = test.awaited_message();
        assert_turn_of(&started, &echo);
        assert_eq!(echo["params"]["update"]["content"]["text"], EDITED);
        assert_eq!(echo["params"]["update"]["messageId"], group.to_string());
        assert_eq!(
            echo["params"]["_meta"]["caudra"]["controller"]["id"],
            controller.id.to_string()
        );
    }

    fn settled(test: &TestServer) {
        let (sent, arrived) = flume::bounded(1);
        test.session().owner.dispatch(async move {
            sent.send(()).unwrap();
        });
        arrived.recv_timeout(FRAME_TIMEOUT).unwrap();
    }

    fn accepted_prompt(
        test: &mut TestServer,
        requests: &Receiver<SessionRequest>,
        connection: ConnectionId,
        request: i64,
        immediate: bool,
    ) -> (Controller, QueueItemId, CaudraId) {
        test.server.server.handle_message(connection, json!({"id": request, "method": "session/prompt", "params": {"sessionId": test.sid, "prompt": [{"type": "text", "text": PROMPT}], "_meta": {"caudra": {"delivery": "queue"}}}}));
        let SessionRequest::Command(SessionCommand::Queue(QueueRequest::Submit {
            controller: Some(controller),
            prompt: QueuePrompt::Prepared(input),
            reply,
            ..
        })) = requests.recv_timeout(FRAME_TIMEOUT).unwrap()
        else {
            panic!("expected a queued prompt");
        };
        let id = QueueItemId::new();
        test.session().owner.events().with_sequence(|sequence| {
            reply.send(Ok(QueueAdmission {
                outcome: if immediate {
                    QueueOutcome::Started { id, run_id: RUN }
                } else {
                    QueueOutcome::Queued(QueueReceipt { id, position: 0 })
                },
                sequence,
            }))
        });
        settled(test);
        (controller, id, input.message_id.unwrap())
    }

    fn cancel(test: &mut TestServer, run_id: Option<u64>) {
        test.server.handle_message(json!({"id": CANCEL_ID, "method": SESSION_CANCEL_FENCED, "params": {"sessionId": test.sid, "_meta": {"caudra": {"runId": run_id}}}}));
    }

    #[test]
    fn adopted_commands_and_replies_follow_the_session_operation_order() {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        for (id, method, params) in [
            (
                TITLE_ID,
                SESSION_RENAME,
                json!({"sessionId": test.sid, "title": PROMPT}),
            ),
            (
                REWIND_ID,
                SESSION_REWIND,
                json!({"sessionId": test.sid, "messageId": CaudraId::generate()}),
            ),
            (
                GUIDE_ID,
                TASK_GUIDE,
                json!({"sessionId": test.sid, "taskId": TASK, "message": PROMPT}),
            ),
        ] {
            test.server
                .handle_message(json!({"id": id, "method": method, "params": params}));
        }
        cancel(&mut test, Some(RUN));
        for id in [TITLE_ID, REWIND_ID, GUIDE_ID] {
            let request = control_request(&requests);
            assert!(matches!(
                (&request, id),
                (
                    SessionRequest::Command(SessionCommand::SetTitle { .. }),
                    TITLE_ID
                ) | (
                    SessionRequest::Command(SessionCommand::Rewind { .. }),
                    REWIND_ID
                ) | (
                    SessionRequest::Command(SessionCommand::GuideTask { .. }),
                    GUIDE_ID
                )
            ));
            assert!(requests.is_empty());
            assert!(test.frames.drain().next().is_none());
            request.reject(ControlError::Closed);
            assert_eq!(test.awaited_message()["id"], id);
        }
        let SessionRequest::Command(SessionCommand::CancelRun { target, reply }) =
            control_request(&requests)
        else {
            panic!("expected cancellation after the preceding owner commands");
        };
        assert_eq!(target, CancelTarget::Run(RUN));
        reply.send(Ok(CancelOutcome::Stale { current: None }));
        assert_eq!(test.awaited_message()["id"], CANCEL_ID);
    }

    #[test_case(Some(RUN), CancelOutcome::Stale { current: Some(NEXT_RUN) }, json!({"status": "stale", "currentRunId": NEXT_RUN}); "stale")]
    #[test_case(Some(RUN), CancelOutcome::Stale { current: None }, json!({"status": "stale", "currentRunId": null}); "stale_while_idle")]
    #[test_case(None, CancelOutcome::Idle, json!({"status": "idle"}); "idle")]
    #[test_case(Some(NEXT_RUN), CancelOutcome::NotIssued, json!({"status": "notIssued"}); "not_issued")]
    #[test_case(Some(RUN), CancelOutcome::Cancelled { run_id: RUN }, json!({"status": "cancelled", "runId": RUN}); "cancelled")]
    fn cancellation_reports_the_owner_receipt_as_success(
        run: Option<u64>,
        outcome: CancelOutcome,
        expected: Value,
    ) {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        cancel(&mut test, run);
        let SessionRequest::Command(SessionCommand::CancelRun { target, reply }) =
            requests.recv_timeout(FRAME_TIMEOUT).unwrap()
        else {
            panic!("expected run-fenced cancellation");
        };
        assert_eq!(target, run.map_or(CancelTarget::Current, CancelTarget::Run));
        reply.send(Ok(outcome));
        let response = test.awaited_message();
        assert_eq!(response["id"], CANCEL_ID);
        assert_eq!(response["result"]["_meta"]["caudra"]["cancel"], expected);
        assert!(response.get("error").is_none());
        assert!(requests.is_empty());
    }

    #[test_case(true; "stale")]
    #[test_case(false; "current")]
    fn fenced_cancel_notification_keeps_unclaimed_controller_prompts(stale: bool) {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        let (_, _, message_id) =
            accepted_prompt(&mut test, &requests, ConnectionId::TEST, PROMPT_ID, false);
        test.server
            .handle_message(json!({"method": SESSION_CANCEL, "params": {
                "sessionId": test.sid, "_meta": {"caudra": {"runId": RUN}}
            }}));
        let SessionRequest::Command(SessionCommand::CancelRun { target, reply }) =
            requests.recv_timeout(FRAME_TIMEOUT).unwrap()
        else {
            panic!("expected run-fenced cancellation without queue withdrawal");
        };
        assert_eq!(target, CancelTarget::Run(RUN));
        reply.send(Ok(if stale {
            CancelOutcome::Stale {
                current: Some(NEXT_RUN),
            }
        } else {
            CancelOutcome::Cancelled { run_id: RUN }
        }));
        settled(&test);
        let pending = locked(&test.session().pending);
        let turns = &pending.turns;
        assert_eq!(turns.prompts.len(), 1);
        assert_eq!(turns.prompts[0].group, message_id);
        assert!(requests.is_empty());
        assert!(test.frames.drain().next().is_none());
    }

    #[test_case(json!("7"); "string")]
    #[test_case(json!(-1); "negative")]
    fn malformed_cancel_fences_do_not_cancel_the_current_run(run: Value) {
        let mut test = TestServer::with_session();
        let requests = test.adopt_session_control();
        test.server
            .handle_message(json!({"id": CANCEL_ID, "method": SESSION_CANCEL_FENCED,
                "params": {"sessionId": test.sid, "_meta": {"caudra": {"runId": run}}}
            }));
        assert!(test.next_message().get("error").is_some());
        assert!(requests.is_empty());
    }

    #[test_case(false, false; "cancel_queued")]
    #[test_case(true, false; "disconnect_queued")]
    #[test_case(false, true; "cancel_unclaimed_immediate")]
    #[test_case(true, true; "disconnect_unclaimed_immediate")]
    fn cancel_or_detach_withdraws_only_the_sending_controller(detach: bool, immediate: bool) {
        let mut test = TestServer::with_session();
        test.server.hosting = Hosting::Shared { budget: usize::MAX };
        let requests = test.adopt_session_control();
        let (other, other_frames) = test.connect();
        let outbound = test.server.reach(other).unwrap().clone();
        test.session().outbound.join(&outbound);
        let (mine, mine_id, mine_message) = accepted_prompt(
            &mut test,
            &requests,
            ConnectionId::TEST,
            PROMPT_ID,
            immediate,
        );
        let (_, _, other_message) =
            accepted_prompt(&mut test, &requests, other, SECOND_PROMPT_ID, false);
        test.session_mut().start_pump(no_server(), None);
        if detach {
            assert!(
                test.server
                    .handle_incoming(Incoming::Disconnected(ConnectionId::TEST))
                    .is_continue()
            );
        } else {
            cancel(&mut test, None);
        }
        let SessionRequest::Command(SessionCommand::Queue(QueueRequest::WithdrawController {
            controller,
            reply,
        })) = requests.recv_timeout(FRAME_TIMEOUT).unwrap()
        else {
            panic!("expected controller withdrawal");
        };
        assert_eq!(controller, mine.id);
        assert!(requests.is_empty());
        reply.send(Ok(QueueWithdrawal {
            revision: 1,
            removed: vec![QueueRemoval {
                id: mine_id,
                message_id: Some(mine_message),
            }],
        }));
        if !detach {
            let SessionRequest::Command(SessionCommand::CancelRun { target, reply }) =
                requests.recv_timeout(FRAME_TIMEOUT).unwrap()
            else {
                panic!("expected current-run cancellation after withdrawal");
            };
            assert_eq!(target, CancelTarget::Current);
            reply.send(Ok(CancelOutcome::Cancelled { run_id: RUN }));
            assert!(response(&mut test, CANCEL_ID).get("error").is_none());
        }
        settled(&test);
        assert_eq!(
            locked(&test.session().pending).turns.prompts.len(),
            2,
            "{OWNER_ANNOUNCES_REMOVALS}"
        );
        publish(
            &test,
            AgentEvent::QueueItemRemoved {
                id: mine_id,
                message_id: Some(mine_message),
            },
        );
        publish(
            &test,
            AgentEvent::TextDelta {
                text: PROMPT.into(),
            },
        );
        while other_frames.recv_timeout(FRAME_TIMEOUT).unwrap().message()["params"]["update"]["content"]
            ["text"]
            != PROMPT
        {}
        {
            let pending = locked(&test.session().pending);
            assert_eq!(pending.turns.prompts.len(), 1);
            assert_eq!(pending.turns.prompts[0].group, other_message);
            assert_eq!(
                pending.turns.prompts[0].caller.request,
                RequestId::Number(SECOND_PROMPT_ID)
            );
        }
        assert!(matches!(
            control_request(&requests),
            SessionRequest::Command(SessionCommand::Queue(QueueRequest::List { .. }))
        ));
        assert!(requests.is_empty());
        if !detach {
            let cancelled = response(&mut test, PROMPT_ID);
            assert_eq!(cancelled["result"]["stopReason"], CANCELLED);
        }
    }

    /// One controller's cancel calls off what another queued behind the
    /// run: the owner's queue drops it and announces the removal, which
    /// answers it `cancelled` and relists the queue on both connections.
    #[test]
    fn a_cancel_answers_the_prompt_another_controller_queued_behind_the_run() {
        let mut test = TestServer::with_session();
        test.server.hosting = Hosting::Shared { budget: usize::MAX };
        let requests = test.adopt_session_control();
        let (other, other_frames) = test.connect();
        let outbound = test.server.reach(other).unwrap().clone();
        test.session().outbound.join(&outbound);
        let (_, item, message_id) =
            accepted_prompt(&mut test, &requests, other, SECOND_PROMPT_ID, false);
        test.session_mut().start_pump(no_server(), None);

        cancel(&mut test, None);
        let SessionRequest::Command(SessionCommand::CancelRun { target, reply }) =
            control_request(&requests)
        else {
            panic!("expected a cancel without withdrawing another controller's prompt");
        };
        assert_eq!(target, CancelTarget::Current);
        reply.send(Ok(CancelOutcome::Cancelled { run_id: RUN }));
        assert!(response(&mut test, CANCEL_ID).get("error").is_none());
        publish(
            &test,
            AgentEvent::QueueItemRemoved {
                id: item,
                message_id: Some(message_id),
            },
        );
        let SessionRequest::Command(SessionCommand::Queue(QueueRequest::List { reply })) =
            control_request(&requests)
        else {
            panic!("expected the queue relisted after the removal");
        };
        reply.send(Ok(QueueListing {
            revision: QUEUE_REVISION,
            delivery: Default::default(),
            entries: Vec::new(),
        }));

        let relisted = |frame: &Value| frame["method"] == QUEUE_CHANGED;
        while !relisted(&test.awaited_message()) {}
        let mut answered = None;
        loop {
            let frame = other_frames.recv_timeout(FRAME_TIMEOUT).unwrap().message();
            if frame["id"] == SECOND_PROMPT_ID {
                answered = Some(frame["result"]["stopReason"].clone());
            } else if relisted(&frame) {
                assert_eq!(frame["params"]["items"], json!([]));
                break;
            }
        }
        assert_eq!(answered, Some(json!(CANCELLED)));
        assert!(locked(&test.session().pending).turns.prompts.is_empty());
    }
}
