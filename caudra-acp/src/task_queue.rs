//! The guidance waiting for a session's running tasks, which a client that announced
//! `caudra/taskQueue` lists and changes, and how it hears each change.

use agent_client_protocol_schema::v1::{AgentResponse, Error as AcpError, SessionId};
use caudra_agent::task_guidance::{
    GuidanceRefusal, TaskGuidance, TaskGuidanceChange, TaskGuidanceListing,
};
use caudra_agent::{PromptAdmission, QueueChangeRefusal, QueueDelivery, QueueItemId};
use caudra_storage::id::ControllerId;
use flume::Receiver;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::dispatch::ext_response;
use crate::errors::parse_params;
use crate::outbound::{Caller, ConnectionId, Outbound};
use crate::prompt_queue::{
    DELIVERY_BATCH, DELIVERY_SEPARATE, DeliveryMode, REASON_BEING_EDITED, STATUS_APPLIED,
    STATUS_NOT_APPLIED, STATUS_STALE,
};
use crate::server::{Connection, Server};
use crate::session::SessionState;

/// Lists the guidance waiting for each running task of a session: `sessionId`.
pub(crate) const TASK_QUEUE_LIST: &str = "_caudra/task/queue/list";
/// Gives a user's waiting guidance new text in one step, keeping what it carries beside it.
pub(crate) const TASK_QUEUE_EDIT: &str = "_caudra/task/queue/edit";
pub(crate) const TASK_QUEUE_REMOVE: &str = "_caudra/task/queue/remove";
pub(crate) const TASK_QUEUE_MOVE: &str = "_caudra/task/queue/move";
/// Makes a user's waiting guidance the one that replaces the task's current turn.
pub(crate) const TASK_QUEUE_REPLACE: &str = "_caudra/task/queue/replace";
pub(crate) const TASK_QUEUE_DELIVERY: &str = "_caudra/task/queue/delivery";
/// Tells a connection keeping task guidance queues how one task's queue changed.
pub(crate) const TASK_QUEUE_CHANGED: &str = "_caudra/task/queue/changed";
/// The session feature a connection keeping task guidance queues is offered.
pub(crate) const TASK_QUEUE_FEATURE: &str = "task/queue";
/// The `clientCapabilities._meta` flag a structured client keeps task guidance queues by.
pub(crate) const CLIENT_TASK_QUEUE: &str = "caudra/taskQueue";
const LANE_STEER: &str = "steer";
const LANE_REPLACING: &str = "replacing";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionTarget {
    session_id: SessionId,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TaskTarget {
    session_id: SessionId,
    task_id: String,
    expected_revision: u64,
}

/// A task queue item a client names by the string id each listing gives it.
#[derive(Deserialize)]
struct ItemTarget {
    #[serde(flatten)]
    task: TaskTarget,
    id: String,
}

impl ItemTarget {
    /// The task and the item named, `None` for an id no item could have.
    fn named(self) -> (TaskTarget, Option<QueueItemId>) {
        (self.task, self.id.parse().ok())
    }
}

#[derive(Deserialize)]
struct ItemEdit {
    #[serde(flatten)]
    item: ItemTarget,
    text: String,
}

#[derive(Deserialize)]
struct ItemMove {
    #[serde(flatten)]
    item: ItemTarget,
    up: bool,
}

#[derive(Deserialize)]
struct DeliveryChange {
    #[serde(flatten)]
    task: TaskTarget,
    delivery: DeliveryMode,
}

/// One change a client asks of a task's queue, fenced at the revision it read.
enum Change {
    Edit(QueueItemId, String),
    Remove(QueueItemId),
    Move(QueueItemId, bool),
    Replace(QueueItemId),
    Delivery(QueueDelivery),
}

impl Change {
    /// The change `method` asks of a task, `None` when it names an item by an id no item
    /// could have.
    fn parse(method: &str, raw: &Value) -> Result<(TaskTarget, Option<Self>), AcpError> {
        let item = |target: ItemTarget, change: fn(QueueItemId) -> Self| {
            let (task, id) = target.named();
            (task, id.map(change))
        };
        match method {
            TASK_QUEUE_EDIT => parse_params::<ItemEdit>(raw).map(|edit| {
                let (task, id) = edit.item.named();
                (task, id.map(|id| Self::Edit(id, edit.text)))
            }),
            TASK_QUEUE_REMOVE => {
                parse_params::<ItemTarget>(raw).map(|target| item(target, Self::Remove))
            }
            TASK_QUEUE_MOVE => parse_params::<ItemMove>(raw).map(|moved| {
                let (task, id) = moved.item.named();
                (task, id.map(|id| Self::Move(id, moved.up)))
            }),
            TASK_QUEUE_REPLACE => {
                parse_params::<ItemTarget>(raw).map(|target| item(target, Self::Replace))
            }
            TASK_QUEUE_DELIVERY => parse_params::<DeliveryChange>(raw).map(|change| {
                let delivery = match change.delivery {
                    DeliveryMode::Separate => QueueDelivery::Separate,
                    DeliveryMode::Batch => QueueDelivery::TogetherNextTurn,
                };
                (change.task, Some(Self::Delivery(delivery)))
            }),
            _ => Err(AcpError::method_not_found()),
        }
    }

    fn apply(
        self,
        registry: &TaskGuidance,
        task_id: &str,
        expected: u64,
    ) -> Result<(), GuidanceRefusal> {
        let expected = Some(expected);
        match self {
            Self::Edit(id, text) => registry.edit(task_id, id, text, expected),
            Self::Remove(id) => registry.remove(task_id, id, expected).map(drop),
            Self::Move(id, up) => registry.move_item(task_id, id, up, expected),
            Self::Replace(id) => registry.promote(task_id, id, expected).map(drop),
            Self::Delivery(delivery) => registry.set_delivery(task_id, delivery, expected),
        }
    }

    fn item(&self) -> Option<QueueItemId> {
        match self {
            Self::Edit(id, _) | Self::Remove(id) | Self::Move(id, _) | Self::Replace(id) => {
                Some(*id)
            }
            Self::Delivery(_) => None,
        }
    }
}

/// A task's waiting guidance as `_caudra/task/queue/list` and every answer show it.
fn task_queue(task_id: &str, listing: &TaskGuidanceListing) -> Value {
    let items: Vec<Value> = listing
        .items
        .iter()
        .map(|entry| {
            let lane = match entry.admission {
                PromptAdmission::Interrupt => LANE_REPLACING,
                PromptAdmission::Queue | PromptAdmission::Steer => LANE_STEER,
            };
            json!({
                "id": entry.id.to_string(),
                "text": entry.text,
                "editing": entry.editing,
                "lane": lane,
                "fromAgent": entry.from_agent,
            })
        })
        .collect();
    json!({
        "taskId": task_id,
        "revision": listing.revision,
        "delivery": delivery(listing.delivery),
        "items": items,
    })
}

fn delivery(delivery: QueueDelivery) -> &'static str {
    match delivery {
        QueueDelivery::Separate => DELIVERY_SEPARATE,
        QueueDelivery::TogetherNextTurn => DELIVERY_BATCH,
    }
}

/// `_caudra/task/queue/changed` for session `sid`, carrying what the task ended without
/// reading of the guidance the controller `to` sent, where it names one.
pub(crate) fn changed(
    sid: &SessionId,
    change: &TaskGuidanceChange,
    to: Option<ControllerId>,
) -> Value {
    let mut params = task_queue(&change.task_id, &change.listing);
    params["sessionId"] = json!(sid);
    if change.ended {
        params["items"] = json!([]);
        params["ended"] = json!(true);
    }
    let withdrawn: Vec<Value> = change
        .withdrawn
        .iter()
        .filter(|guidance| to.is_some() && guidance.to == to)
        .map(|guidance| json!({"id": guidance.id.to_string(), "text": guidance.text}))
        .collect();
    if !withdrawn.is_empty() {
        params["withdrawn"] = json!(withdrawn);
    }
    params
}

/// Tells the session `sid`'s connections keeping task guidance queues each of `changes`,
/// until the pump that spawned it drops it.
pub(crate) async fn watch(
    changes: Receiver<TaskGuidanceChange>,
    outbound: Outbound,
    sid: SessionId,
) {
    while let Ok(change) = changes.recv_async().await {
        outbound.notify_task_queue(&sid, &change);
    }
}

/// What a change came to, as every `_caudra/task/queue/*` change answers it.
fn outcome(changed: Result<(), GuidanceRefusal>, item: Option<QueueItemId>) -> Value {
    match changed {
        Ok(()) => json!({"status": STATUS_APPLIED}),
        Err(GuidanceRefusal::Stale { expected, actual }) => {
            json!({"status": STATUS_STALE, "expectedRevision": expected, "actualRevision": actual})
        }
        Err(GuidanceRefusal::Refused(QueueChangeRefusal::BeingEdited)) => {
            json!({"status": STATUS_NOT_APPLIED, "reason": REASON_BEING_EDITED, "id": item.map(|id| id.to_string())})
        }
        Err(GuidanceRefusal::Refused(reason)) => {
            json!({"status": STATUS_NOT_APPLIED, "reason": reason})
        }
    }
}

impl Server {
    /// Lists or changes the guidance waiting for a session's tasks, for a connection that
    /// keeps task guidance queues. Any other connection, and a session whose agent runs
    /// elsewhere, is answered as if no such method existed. An applied change is told to
    /// every such connection attached to the session before the answer.
    pub(crate) fn task_queue_request(&self, method: &str, caller: Caller, raw: &Value) {
        let result = self.change_task_queue(method, &caller, raw);
        self.respond(caller, result);
    }

    fn change_task_queue(
        &self,
        method: &str,
        caller: &Caller,
        raw: &Value,
    ) -> Result<AgentResponse, AcpError> {
        if !self.keeps_task_queues(caller.connection) {
            return Err(AcpError::method_not_found());
        }
        if method == TASK_QUEUE_LIST {
            let target = parse_params::<SessionTarget>(raw)?;
            let state = self.keeping_task_queues(&target.session_id, caller)?;
            let tasks: Vec<Value> = state
                .owner
                .task_guidance()
                .listings()
                .iter()
                .map(|(task_id, listing)| task_queue(task_id, listing))
                .collect();
            return ext_response(&json!({"tasks": tasks}));
        }
        let (target, change) = Change::parse(method, raw)?;
        let state = self.keeping_task_queues(&target.session_id, caller)?;
        let registry = state.owner.task_guidance();
        let item = change.as_ref().and_then(Change::item);
        let changed = change.map_or(Err(QueueChangeRefusal::Gone.into()), |change| {
            change.apply(registry, &target.task_id, target.expected_revision)
        });
        let listing = registry.listing(&target.task_id);
        let changed = changed.and_then(|()| match listing {
            Some(_) => Ok(()),
            None => Err(QueueChangeRefusal::Gone.into()),
        });
        if changed.is_ok()
            && let Some(listing) = &listing
        {
            state.outbound.notify_task_queue(
                &target.session_id,
                &TaskGuidanceChange {
                    task_id: target.task_id.clone(),
                    listing: listing.clone(),
                    withdrawn: Vec::new(),
                    ended: false,
                },
            );
        }
        let queue = listing.map(|listing| task_queue(&target.task_id, &listing));
        ext_response(&json!({"outcome": outcome(changed, item), "queue": queue}))
    }

    /// Whether `connection` announced `caudra/taskQueue`.
    pub(crate) fn keeps_task_queues(&self, connection: ConnectionId) -> bool {
        self.connections
            .get(&connection)
            .is_some_and(Connection::keeps_task_queues)
    }

    /// Session `sid`, attached to `caller`, unless its agent runs elsewhere.
    fn keeping_task_queues(
        &self,
        sid: &SessionId,
        caller: &Caller,
    ) -> Result<&SessionState, AcpError> {
        let state = self.attached(sid, caller.connection)?;
        if state.remote {
            return Err(AcpError::method_not_found());
        }
        Ok(state)
    }
}

#[cfg(test)]
mod tests {
    use agent_client_protocol_schema::v1::ErrorCode;
    use std::mem;

    use caudra_agent::{SteeringQueue, SteeringQueueReceiver, steering_queue};
    use test_case::test_case;

    use super::*;
    use crate::asks::ClientProfile;
    use crate::test_support::{TestServer, guidance_input, hold_task};

    const TASK: &str = "toolu_guided";
    const OTHER_TASK: &str = "toolu_another";
    const UNHELD_TASK: &str = "toolu_ended";
    const FIRST: &str = "Skip the generated files.";
    const SECOND: &str = "Then run the tests.";
    const EDITED: &str = "Skip the vendored files.";
    const FROM_AGENT: &str = "Report back first.";
    const REQUEST_ID: i64 = 31;
    const REASON_FROM_AGENT: &str = "fromAgent";
    const REASON_GONE: &str = "gone";
    const MALFORMED_ID: &str = "item-1";

    /// A session `TASK` reads guidance in, whose one connection keeps task guidance queues
    /// where `task_queue`, holding [`FIRST`] then [`SECOND`] from a user.
    struct Guided {
        test: TestServer,
        registry: TaskGuidance,
        ids: [QueueItemId; 2],
        held: (SteeringQueue, SteeringQueueReceiver),
    }

    fn guided(task_queue: bool) -> Guided {
        let mut test = TestServer::with_session();
        let client = ClientProfile {
            structured: true,
            task_queue,
            ..ClientProfile::default()
        };
        test.session().outbound.renders(&client.ask_caps());
        *test.server.client() = Some(client);
        let registry = test.session().owner.task_guidance().clone();
        let held = hold_task(&registry, TASK);
        let ids = [FIRST, SECOND].map(|text| {
            registry
                .guide(TASK, guidance_input(text), false, None)
                .expect("the task holds a queue")
                .id
        });
        Guided {
            test,
            registry,
            ids,
            held,
        }
    }

    impl Guided {
        fn revision(&self) -> u64 {
            self.registry
                .listing(TASK)
                .expect("the task holds a queue")
                .revision
        }

        /// The frames `method` with `params`, under the session, brings up to its answer.
        fn ask(&mut self, method: &str, mut params: Value) -> Vec<Value> {
            params["sessionId"] = json!(self.test.sid);
            self.test.server.handle_message(json!({
                "jsonrpc": "2.0", "id": REQUEST_ID, "method": method, "params": params,
            }));
            let mut frames = Vec::new();
            loop {
                let frame = self.test.next_message();
                let answered = frame["id"] == REQUEST_ID;
                frames.push(frame);
                if answered {
                    return frames;
                }
            }
        }

        /// The answer `method` with `params`, fenced at `expected`, gets about `TASK`.
        fn change(&mut self, method: &str, mut params: Value, expected: u64) -> Vec<Value> {
            params["taskId"] = json!(TASK);
            params["expectedRevision"] = json!(expected);
            self.ask(method, params)
        }
    }

    fn change_params(method: &str, id: QueueItemId) -> Value {
        match method {
            TASK_QUEUE_EDIT => json!({"id": id.to_string(), "text": EDITED}),
            TASK_QUEUE_MOVE => json!({"id": id.to_string(), "up": false}),
            TASK_QUEUE_DELIVERY => json!({"delivery": DELIVERY_BATCH}),
            _ => json!({"id": id.to_string()}),
        }
    }

    /// Each item's text and lane, then the delivery in force.
    fn summary(queue: &Value) -> String {
        let items: Vec<String> = queue["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| {
                format!(
                    "{}:{}",
                    item["text"].as_str().unwrap(),
                    item["lane"].as_str().unwrap()
                )
            })
            .collect();
        format!(
            "{} {}",
            items.join(","),
            queue["delivery"].as_str().unwrap()
        )
    }

    /// A task that ended lists nothing waiting, even guidance an observed end leaves queued.
    #[test_case(false => 2 ; "running")]
    #[test_case(true => 0 ; "ended")]
    fn an_ended_task_is_told_with_nothing_waiting(ended: bool) -> usize {
        let guided = guided(true);
        let change = TaskGuidanceChange {
            task_id: TASK.into(),
            listing: guided
                .registry
                .listing(TASK)
                .expect("the task holds a queue"),
            withdrawn: Vec::new(),
            ended,
        };

        changed(&guided.test.sid, &change, None)["items"]
            .as_array()
            .map_or(0, Vec::len)
    }

    #[test_case(TASK_QUEUE_EDIT, 0 => format!("{EDITED}:steer,{SECOND}:steer separate") ; "edit")]
    #[test_case(TASK_QUEUE_REMOVE, 0 => format!("{SECOND}:steer separate") ; "remove")]
    #[test_case(TASK_QUEUE_MOVE, 0 => format!("{SECOND}:steer,{FIRST}:steer separate") ; "move")]
    #[test_case(TASK_QUEUE_REPLACE, 1 => format!("{FIRST}:steer,{SECOND}:replacing separate") ; "replace")]
    #[test_case(TASK_QUEUE_DELIVERY, 0 => format!("{FIRST}:steer,{SECOND}:steer batch") ; "delivery")]
    fn each_task_queue_method_reaches_the_registry(method: &str, item: usize) -> String {
        let mut guided = guided(true);
        let expected = guided.revision();

        let frames = guided.change(method, change_params(method, guided.ids[item]), expected);

        let [told, answer] = frames.as_slice() else {
            panic!("one change told, then the answer: {frames:?}");
        };
        let result = &answer["result"];
        assert_eq!(result["outcome"], json!({"status": STATUS_APPLIED}));
        let listing = guided.registry.listing(TASK).unwrap();
        assert_eq!(result["queue"], task_queue(TASK, &listing));
        assert_eq!(told["method"], TASK_QUEUE_CHANGED);
        assert_eq!(told["params"]["revision"], listing.revision);
        assert_eq!(told["params"]["items"], result["queue"]["items"]);
        assert_eq!(told["params"]["sessionId"], json!(guided.test.sid));
        summary(&result["queue"])
    }

    #[test_case(TASK_QUEUE_EDIT ; "edit")]
    #[test_case(TASK_QUEUE_REMOVE ; "remove")]
    #[test_case(TASK_QUEUE_MOVE ; "move")]
    #[test_case(TASK_QUEUE_REPLACE ; "replace")]
    #[test_case(TASK_QUEUE_DELIVERY ; "delivery")]
    fn a_stale_task_change_answers_stale_with_the_listing(method: &str) {
        let mut guided = guided(true);
        let actual = guided.revision();
        let before = task_queue(TASK, &guided.registry.listing(TASK).unwrap());

        let frames = guided.change(method, change_params(method, guided.ids[0]), actual + 1);

        let [answer] = frames.as_slice() else {
            panic!("only the answer: {frames:?}");
        };
        assert_eq!(
            answer["result"],
            json!({
                "outcome": {"status": STATUS_STALE, "expectedRevision": actual + 1, "actualRevision": actual},
                "queue": before,
            })
        );
    }

    #[test_case(TASK_QUEUE_EDIT ; "edit")]
    #[test_case(TASK_QUEUE_REMOVE ; "remove")]
    #[test_case(TASK_QUEUE_MOVE ; "move")]
    #[test_case(TASK_QUEUE_REPLACE ; "replace")]
    fn a_change_naming_agent_guidance_answers_from_agent(method: &str) {
        let mut guided = guided(true);
        let agents = guided
            .registry
            .guide_as_agent(TASK, guidance_input(FROM_AGENT), false)
            .unwrap()
            .id;
        let expected = guided.revision();

        let frames = guided.change(method, change_params(method, agents), expected);

        let [answer] = frames.as_slice() else {
            panic!("only the answer: {frames:?}");
        };
        assert_eq!(
            answer["result"]["outcome"],
            json!({"status": STATUS_NOT_APPLIED, "reason": REASON_FROM_AGENT})
        );
        assert_eq!(answer["result"]["queue"]["items"][2]["fromAgent"], true);
    }

    #[test]
    fn a_change_to_guidance_being_edited_answers_being_edited_with_its_id() {
        let mut guided = guided(true);
        guided.registry.begin_edit(TASK, guided.ids[0]).unwrap();
        let expected = guided.revision();

        let frames = guided.change(
            TASK_QUEUE_EDIT,
            change_params(TASK_QUEUE_EDIT, guided.ids[0]),
            expected,
        );

        assert_eq!(
            frames[0]["result"]["outcome"],
            json!({"status": STATUS_NOT_APPLIED, "reason": REASON_BEING_EDITED, "id": guided.ids[0].to_string()})
        );
        assert_eq!(frames[0]["result"]["queue"]["items"][0]["editing"], true);
    }

    #[test_case(TASK_QUEUE_EDIT ; "edit")]
    #[test_case(TASK_QUEUE_REMOVE ; "remove")]
    #[test_case(TASK_QUEUE_MOVE ; "move")]
    #[test_case(TASK_QUEUE_REPLACE ; "replace")]
    #[test_case(TASK_QUEUE_DELIVERY ; "delivery")]
    fn a_task_without_a_queue_answers_gone_and_no_listing(method: &str) {
        let mut guided = guided(true);
        let mut params = change_params(method, guided.ids[0]);
        params["taskId"] = json!(UNHELD_TASK);
        params["expectedRevision"] = json!(guided.revision());

        let frames = guided.ask(method, params);

        assert_eq!(
            frames[0]["result"],
            json!({
                "outcome": {"status": STATUS_NOT_APPLIED, "reason": REASON_GONE},
                "queue": null,
            })
        );
    }

    #[test_case(TASK_QUEUE_EDIT ; "edit")]
    #[test_case(TASK_QUEUE_REMOVE ; "remove")]
    #[test_case(TASK_QUEUE_MOVE ; "move")]
    #[test_case(TASK_QUEUE_REPLACE ; "replace")]
    fn an_id_no_item_could_have_answers_gone(method: &str) {
        let mut guided = guided(true);
        let expected = guided.revision();
        let before = task_queue(TASK, &guided.registry.listing(TASK).unwrap());
        let mut params = change_params(method, guided.ids[0]);
        params["id"] = json!(MALFORMED_ID);

        let frames = guided.change(method, params, expected);

        let [answer] = frames.as_slice() else {
            panic!("only the answer: {frames:?}");
        };
        assert_eq!(
            answer["result"],
            json!({
                "outcome": {"status": STATUS_NOT_APPLIED, "reason": REASON_GONE},
                "queue": before,
            })
        );
    }

    /// A change that lands once the task stopped reading its queue, before the registry
    /// settled it, answers `gone` with no listing and tells nobody.
    #[test_case(TASK_QUEUE_EDIT ; "edit")]
    #[test_case(TASK_QUEUE_REMOVE ; "remove")]
    #[test_case(TASK_QUEUE_MOVE ; "move")]
    #[test_case(TASK_QUEUE_REPLACE ; "replace")]
    #[test_case(TASK_QUEUE_DELIVERY ; "delivery")]
    fn a_change_to_a_queue_its_task_stopped_reading_answers_gone(method: &str) {
        let mut guided = guided(true);
        let expected = guided.revision();
        drop(mem::replace(&mut guided.held, steering_queue()));

        let frames = guided.change(method, change_params(method, guided.ids[0]), expected);

        let [answer] = frames.as_slice() else {
            panic!("only the answer: {frames:?}");
        };
        assert_eq!(
            answer["result"],
            json!({
                "outcome": {"status": STATUS_NOT_APPLIED, "reason": REASON_GONE},
                "queue": null,
            })
        );
    }

    #[test]
    fn a_list_names_each_task_queue_in_task_order() {
        let mut guided = guided(true);
        let _other = hold_task(&guided.registry, OTHER_TASK);
        guided
            .registry
            .guide_as_agent(TASK, guidance_input(FROM_AGENT), true)
            .unwrap();

        let frames = guided.ask(TASK_QUEUE_LIST, json!({}));

        let listed = &frames[0]["result"]["tasks"];
        let listing = guided.registry.listing(TASK).unwrap();
        assert_eq!(listed[0]["taskId"], OTHER_TASK);
        assert_eq!(listed[1], task_queue(TASK, &listing));
        assert_eq!(
            listed[1]["items"][2],
            json!({
                "id": listing.items[2].id.to_string(), "text": FROM_AGENT, "editing": false,
                "lane": LANE_REPLACING, "fromAgent": true,
            })
        );
    }

    #[test_case(false, false ; "a_client_that_never_announced_it")]
    #[test_case(true, true ; "a_session_whose_agent_runs_elsewhere")]
    fn a_connection_without_the_capability_is_refused(task_queue: bool, remote: bool) {
        for method in [
            TASK_QUEUE_LIST,
            TASK_QUEUE_EDIT,
            TASK_QUEUE_REMOVE,
            TASK_QUEUE_MOVE,
            TASK_QUEUE_REPLACE,
            TASK_QUEUE_DELIVERY,
        ] {
            let mut guided = guided(task_queue);
            guided.test.session_mut().remote = remote;
            let expected = guided.revision();
            let before = guided.registry.listing(TASK);

            let frames = guided.change(method, change_params(method, guided.ids[0]), expected);

            assert_eq!(
                frames[0]["error"]["code"],
                i32::from(ErrorCode::MethodNotFound),
                "{method}"
            );
            assert_eq!(guided.registry.listing(TASK), before, "{method}");
        }
    }
}
