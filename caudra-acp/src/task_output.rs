//! What a session's background shells print, read on request and pushed to
//! structured clients as it changes.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use agent_client_protocol_schema::v1::{Error as AcpError, SessionId};
use caudra_agent::background::{self, BackgroundTasks, ShellLive, ShellSnapshot, job_subagent};
use caudra_agent::{BufferSnapshot, SnapshotLine, TaskCard};
use caudra_storage::background::JobKind;
use serde::Deserialize;
use serde_json::{Value, json};
use smol::{Timer, future};

use crate::child_work::unknown_task;
use crate::dispatch::ext_response;
use crate::errors::{invalid_request, invalid_target, parse_params};
use crate::outbound::{Caller, Outbound};
use crate::server::Server;
use crate::structured::{shell_lines, shell_tail};

pub(crate) const TASK_OUTPUT: &str = "_caudra/task/output";
pub(crate) const TASK_OUTPUT_FEATURE: &str = "task/output";
const TASK_OUTPUT_EVENT: &str = "taskOutput";
const UNKNOWN_CALL: &str = "no background shell of the session came from that call";
const RESULT_OUTPUT: &str = "output";
const SUBAGENT_FIELD: &str = "subagentId";
const TYPE_FIELD: &str = "type";
/// A running shell's output reaches the client at most this often.
const PUSH_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OutputRequest {
    session_id: SessionId,
    #[serde(flatten)]
    target: Target,
}

/// A background shell by its task, or by the call that started it in the
/// conversation of `subagent_id`, the session's own when absent.
#[derive(Deserialize)]
#[serde(untagged, rename_all_fields = "camelCase")]
enum Target {
    Task {
        task_id: String,
        invocation_id: Option<String>,
    },
    Call {
        tool_call_id: String,
        subagent_id: Option<String>,
    },
}

impl Target {
    /// The shell of `cards` this names. A task id with an `invocation_id`
    /// that is not its current run is refused as stale.
    fn find<'a>(&self, cards: &'a [TaskCard]) -> Result<&'a TaskCard, AcpError> {
        let mut shells = cards.iter().filter(|card| card.kind == JobKind::Shell);
        match self {
            Self::Task {
                task_id,
                invocation_id,
            } => {
                let card = shells
                    .find(|card| &card.task_id == task_id)
                    .ok_or_else(|| self.missing())?;
                match invocation_id {
                    Some(invocation) if *invocation != card.invocation_id => {
                        Err(invalid_request(background::STALE_INVOCATION))
                    }
                    _ => Ok(card),
                }
            }
            Self::Call {
                tool_call_id,
                subagent_id,
            } => shells
                .filter(|card| {
                    &card.call_id == tool_call_id
                        && job_subagent(&card.owner, cards) == *subagent_id
                })
                .max_by_key(|card| card.created_at)
                .ok_or_else(|| self.missing()),
        }
    }

    /// The refusal of a target that names no shell of the session.
    fn missing(&self) -> AcpError {
        match self {
            Self::Task { task_id, .. } => unknown_task(task_id),
            Self::Call { tool_call_id, .. } => {
                invalid_target(&format!("{UNKNOWN_CALL}: {tool_call_id}"))
            }
        }
    }
}

/// What shell `card` of `cards` printed: `text`, of which only the tail is told.
fn report(card: &TaskCard, cards: &[TaskCard], text: &str, bytes: usize) -> Value {
    let mut report = json!({
        "taskId": card.task_id,
        "invocationId": card.invocation_id,
        "toolCallId": card.call_id,
        "state": card.state,
        "tail": shell_tail(text),
        "bytes": bytes,
        "lines": shell_lines(text),
    });
    if let Some(subagent) = job_subagent(&card.owner, cards) {
        report[SUBAGENT_FIELD] = json!(subagent);
    }
    report
}

fn live_report(card: &TaskCard, cards: &[TaskCard], lines: Arc<Vec<SnapshotLine>>) -> Value {
    let text = BufferSnapshot::from_arc(lines).text();
    report(card, cards, &text, text.len())
}

/// What ended shell `card` of `cards` printed, as its result keeps it.
fn ended_report(card: &TaskCard, cards: &[TaskCard]) -> Value {
    let text = card
        .result
        .as_ref()
        .and_then(|result| result.get(RESULT_OUTPUT))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let bytes = card
        .output_ref
        .as_ref()
        .map_or(text.len(), |reference| reference.byte_count);
    report(card, cards, text, bytes)
}

/// What `_caudra/task/output` answers for `target` on `background`. A task
/// the runtime no longer holds is read from the session's archive.
async fn answer(background: BackgroundTasks, target: Target) -> Result<Value, AcpError> {
    let tasks = background.snapshot();
    let mut cards = tasks.cards().to_vec();
    if let Target::Task { task_id, .. } = &target
        && tasks.card(task_id).is_none()
        && let Ok(card) = background.status_async(task_id).await
    {
        cards.push(card);
    }
    let card = target.find(&cards)?;
    if !card.active() {
        let settled = background.resident_invocation_status(&card.task_id, &card.invocation_id);
        return Ok(ended_report(settled.as_ref().unwrap_or(card), &cards));
    }
    let lines = background
        .shells()
        .snapshot()
        .job_output(card)
        .and_then(ShellLive::lines);
    Ok(lines.map_or_else(
        || report(card, &cards, "", 0),
        |lines| live_report(card, &cards, lines),
    ))
}

impl Server {
    /// Answers what a background shell of a session the caller is attached
    /// to printed so far.
    pub(crate) fn task_output(&self, caller: Caller, raw: &Value) {
        let request = match parse_params::<OutputRequest>(raw) {
            Ok(request) => request,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let state = match self.attached(&request.session_id, caller.connection) {
            Ok(state) => state,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let Some(background) = state.owner.background() else {
            return self.respond(caller, Err(request.target.missing()));
        };
        let outbound = state.outbound.clone();
        smol::spawn(async move {
            let result = answer(background, request.target).await;
            outbound.reply(caller, result.and_then(|answer| ext_response(&answer)));
        })
        .detach();
    }
}

/// A `taskOutput` event's params, of the shell run `invocation` of
/// `subagent`, the session's own when absent.
pub(crate) struct Told {
    invocation: String,
    subagent: Option<String>,
    params: Value,
}

/// The `taskOutput` events a session's running background shells call for,
/// each sent once per change of what it printed.
pub(crate) struct OutputWatch {
    parent: SessionId,
    told: HashMap<String, u64>,
}

impl OutputWatch {
    pub(crate) fn new(parent: SessionId) -> Self {
        Self {
            parent,
            told: HashMap::new(),
        }
    }

    /// The events for what the running shells of `cards` printed since the
    /// last look, by the live output `shells` holds, each beside the shell
    /// run it tells of and the subagent whose shell it is. Forgets the shells
    /// that stopped running.
    pub(crate) fn observe(&mut self, cards: &[TaskCard], shells: &ShellSnapshot) -> Vec<Told> {
        let mut events = Vec::new();
        let mut running = HashMap::new();
        for card in cards
            .iter()
            .filter(|card| card.kind == JobKind::Shell && card.active())
        {
            let Some(live) = shells.job_output(card) else {
                continue;
            };
            let Some(revision) = live.revision() else {
                continue;
            };
            if self.told.get(&card.invocation_id) != Some(&revision)
                && let Some(lines) = live.lines()
            {
                let mut event = live_report(card, cards, lines);
                event[TYPE_FIELD] = json!(TASK_OUTPUT_EVENT);
                events.push(Told {
                    invocation: card.invocation_id.clone(),
                    subagent: job_subagent(&card.owner, cards),
                    params: json!({ "sessionId": self.parent, "runId": null, "event": event }),
                });
            }
            running.insert(card.invocation_id.clone(), revision);
        }
        self.told = running;
        events
    }

    fn watching(&self) -> bool {
        !self.told.is_empty()
    }

    fn running(&self, invocation: &str) -> bool {
        self.told.contains_key(invocation)
    }
}

/// Tells structured clients what the session's running background shells
/// print, at most every [`PUSH_INTERVAL`], until the pump that spawned it
/// drops it. A client attaching meanwhile is told the latest of each.
pub(crate) async fn watch(background: BackgroundTasks, outbound: Outbound, parent: SessionId) {
    let shells = background.shells();
    let mut watch = OutputWatch::new(parent);
    loop {
        let changed = future::or(shells.listen(), background.listen());
        for told in watch.observe(background.snapshot().cards(), &shells.snapshot()) {
            outbound.task_tail(&told.invocation, told.subagent.as_deref(), told.params);
        }
        outbound.task_outputs_running(|invocation| watch.running(invocation));
        if watch.watching() {
            Timer::after(PUSH_INTERVAL).await;
        } else {
            changed.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::slice;

    use agent_client_protocol_schema::v1::ErrorCode;
    use caudra_agent::SharedBuf;
    use caudra_storage::background::JobOwner;
    use test_case::test_case;

    use super::*;
    use crate::child_work::UNKNOWN_TASK;
    use crate::child_work::tests::{
        CALL, INVOCATION, RUNNING, SUCCEEDED, TASK, shell_card, shell_result,
    };
    use crate::errors::unknown_session;
    use crate::structured::{PAGE_BYTES, TAIL_LINES};
    use crate::test_support::{FIXTURE_SESSION_ID, PROMPT_ID, TestServer, web_fixture};

    const PARENT: &str = "parent-session";
    const PRINTED: &str = "Compiling caudra";
    const MORE: &str = "Finished";
    const OLDER_RUN: &str = "invocation-0";
    const SUBAGENT: &str = "tsk_explore-1";
    const SUBAGENT_INVOCATION: &str = "invocation-agent";
    const OTHER_CALL: &str = "toolu_other";
    const JSONRPC_VERSION: &str = "2.0";

    fn printing(lines: &[&str]) -> (Arc<SharedBuf>, ShellSnapshot) {
        let buffer = Arc::new(SharedBuf::new());
        buffer.extend(lines.iter().map(|line| SnapshotLine::plain((*line).into())));
        let live = ShellLive::default();
        live.attach(&buffer);
        let shells = ShellSnapshot {
            executions: Vec::new(),
            jobs: BTreeMap::from([(INVOCATION.to_owned(), live)]),
        };
        (buffer, shells)
    }

    fn subagent_cards() -> Vec<TaskCard> {
        let agent = TaskCard {
            kind: JobKind::Agent,
            task_id: SUBAGENT.into(),
            invocation_id: SUBAGENT_INVOCATION.into(),
            ..shell_card(RUNNING, None)
        };
        let shell = TaskCard {
            owner: JobOwner::Child {
                invocation_id: SUBAGENT_INVOCATION.into(),
            },
            ..shell_card(RUNNING, None)
        };
        vec![agent, shell]
    }

    fn events(watch: &mut OutputWatch, cards: &[TaskCard], shells: &ShellSnapshot) -> Vec<Value> {
        watch
            .observe(cards, shells)
            .into_iter()
            .map(|told| told.params["event"].clone())
            .collect()
    }

    #[test]
    fn a_running_shell_is_told_once_per_change_of_what_it_printed() {
        let (buffer, shells) = printing(&[PRINTED]);
        let cards = [shell_card(RUNNING, None)];
        let mut watch = OutputWatch::new(SessionId::from(PARENT));

        let first = events(&mut watch, &cards, &shells);
        let unchanged = events(&mut watch, &cards, &shells);
        buffer.append(SnapshotLine::plain(MORE.into()));
        let changed = events(&mut watch, &cards, &shells);

        let both = format!("{PRINTED}\n{MORE}");
        assert_eq!(
            first,
            [json!({
                "type": TASK_OUTPUT_EVENT, "taskId": TASK, "invocationId": INVOCATION,
                "toolCallId": CALL, "state": RUNNING,
                "tail": PRINTED, "bytes": PRINTED.len(), "lines": 1,
            })]
        );
        assert!(unchanged.is_empty());
        assert_eq!(changed[0]["tail"], both);
        assert_eq!(changed[0]["bytes"], both.len());
        assert_eq!(changed[0]["lines"], 2);
    }

    #[test]
    fn a_shell_that_stopped_running_is_no_longer_watched() {
        let (_buffer, shells) = printing(&[PRINTED]);
        let mut watch = OutputWatch::new(SessionId::from(PARENT));
        events(&mut watch, &[shell_card(RUNNING, None)], &shells);

        let ended = events(&mut watch, &[shell_card(SUCCEEDED, None)], &shells);

        assert!(ended.is_empty());
        assert!(!watch.watching());
    }

    #[test]
    fn a_long_output_is_told_by_its_tail_and_its_whole_size() {
        let long = "é".repeat(PAGE_BYTES);
        let (_buffer, shells) = printing(&[&long]);
        let mut watch = OutputWatch::new(SessionId::from(PARENT));

        let [event] = events(&mut watch, &[shell_card(RUNNING, None)], &shells)
            .try_into()
            .unwrap();

        assert_eq!(event["bytes"], long.len());
        assert_eq!(event["tail"].as_str().unwrap().len(), PAGE_BYTES);
    }

    #[test]
    fn a_subagent_shell_names_its_subagent() {
        let (_buffer, shells) = printing(&[PRINTED]);
        let mut watch = OutputWatch::new(SessionId::from(PARENT));

        let told = watch.observe(&subagent_cards(), &shells);

        assert_eq!(told[0].params["event"][SUBAGENT_FIELD], SUBAGENT);
        assert_eq!(told[0].subagent.as_deref(), Some(SUBAGENT));
    }

    #[test]
    fn a_long_output_tells_how_many_lines_its_tail_leaves_out() {
        let rows: Vec<String> = (0..2 * TAIL_LINES).map(|row| row.to_string()).collect();
        let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
        let (_buffer, shells) = printing(&rows);
        let mut watch = OutputWatch::new(SessionId::from(PARENT));

        let [event] = events(&mut watch, &[shell_card(RUNNING, None)], &shells)
            .try_into()
            .unwrap();

        assert_eq!(event["lines"], 2 * TAIL_LINES);
        assert_eq!(event["tail"].as_str().unwrap().lines().count(), TAIL_LINES);
    }

    #[test]
    fn an_ended_shell_answers_the_tail_of_its_result() {
        let card = shell_card(SUCCEEDED, Some(shell_result(PRINTED)));

        let answer = ended_report(&card, &[]);

        assert_eq!(answer["tail"], PRINTED);
        assert_eq!(answer["bytes"], PRINTED.len());
        assert_eq!(answer["state"], SUCCEEDED);
    }

    fn task(invocation_id: Option<&str>) -> Target {
        Target::Task {
            task_id: TASK.into(),
            invocation_id: invocation_id.map(str::to_owned),
        }
    }

    fn call(tool_call_id: &str, subagent_id: Option<&str>) -> Target {
        Target::Call {
            tool_call_id: tool_call_id.into(),
            subagent_id: subagent_id.map(str::to_owned),
        }
    }

    #[test_case(task(None) ; "its_task")]
    #[test_case(task(Some(INVOCATION)) ; "its_current_run")]
    #[test_case(call(CALL, Some(SUBAGENT)) ; "its_call_in_the_subagent")]
    fn a_target_finds_the_shell_it_names(target: Target) {
        let cards = subagent_cards();

        assert_eq!(target.find(&cards).unwrap(), &cards[1]);
    }

    #[test_case(task(Some(OLDER_RUN)), ErrorCode::InvalidRequest, background::STALE_INVOCATION ; "an_older_run")]
    #[test_case(Target::Task { task_id: SUBAGENT.into(), invocation_id: None }, ErrorCode::InvalidParams, UNKNOWN_TASK ; "a_task_that_is_no_shell")]
    #[test_case(call(CALL, None), ErrorCode::InvalidParams, UNKNOWN_CALL ; "the_call_in_another_conversation")]
    #[test_case(call(OTHER_CALL, Some(SUBAGENT)), ErrorCode::InvalidParams, UNKNOWN_CALL ; "a_call_that_started_none")]
    fn a_target_naming_no_current_shell_is_refused(
        target: Target,
        code: ErrorCode,
        expected: &str,
    ) {
        let error = target.find(&subagent_cards()).unwrap_err();

        assert_eq!(error.code, code);
        assert!(error.message.starts_with(expected), "{}", error.message);
    }

    fn request(params: Value) -> Value {
        json!({"jsonrpc": JSONRPC_VERSION, "id": PROMPT_ID, "method": TASK_OUTPUT, "params": params})
    }

    #[test]
    fn a_connection_not_attached_reads_no_output() {
        let mut test = TestServer::with_session();
        let (stranger, frames) = test.connect();

        Server::handle_message(
            &mut test.server,
            stranger,
            request(json!({"sessionId": test.sid, "taskId": TASK})),
        );

        let errors: Vec<Value> = frames
            .drain()
            .map(|frame| frame.message()["error"].clone())
            .collect();
        let unknown = serde_json::to_value(unknown_session(&test.sid)).unwrap();
        assert_eq!(errors, [unknown]);
    }

    #[test_case(json!({"taskId": TASK}), UNKNOWN_TASK ; "by_task")]
    #[test_case(json!({"toolCallId": CALL}), UNKNOWN_CALL ; "by_call")]
    fn a_session_without_background_tasks_has_no_shell_to_read(mut params: Value, expected: &str) {
        let mut test = TestServer::with_session();
        params["sessionId"] = json!(test.sid);

        test.server.handle_message(request(params));

        let message = test.next_message()["error"]["message"].clone();
        assert!(message.as_str().unwrap().starts_with(expected), "{message}");
    }

    #[test]
    fn task_output_speaks_what_the_web_client_reads() {
        let by_task =
            json!({"sessionId": FIXTURE_SESSION_ID, "taskId": TASK, "invocationId": INVOCATION});
        let by_call =
            json!({"sessionId": FIXTURE_SESSION_ID, "toolCallId": CALL, "subagentId": SUBAGENT});
        for params in [&by_task, &by_call] {
            parse_params::<OutputRequest>(&request(params.clone())).unwrap();
        }
        let (_buffer, shells) = printing(&[PRINTED]);
        let cards = subagent_cards();
        let [Told { params: pushed, .. }] = <[Told; 1]>::try_from(
            OutputWatch::new(SessionId::from(FIXTURE_SESSION_ID)).observe(&cards, &shells),
        )
        .ok()
        .unwrap();
        let ended = shell_card(SUCCEEDED, Some(shell_result(PRINTED)));

        web_fixture("task-output", &by_task);
        web_fixture("task-output-call", &by_call);
        web_fixture("task-output-event", &pushed);
        web_fixture(
            "task-output-result",
            &ended_report(&ended, slice::from_ref(&ended)),
        );
    }
}
