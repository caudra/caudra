//! What a client reads of a session's tasks and how it guides one, beside
//! `_caudra/task/kill`.

use std::path::Path;
use std::sync::Arc;

use agent_client_protocol_schema::v1::{Error as AcpError, SessionId, SessionUpdate};
use caudra_agent::background::BackgroundTasks;
use caudra_agent::headless::GuideError;
use caudra_agent::tools::ToolRegistry;
use caudra_agent::types::WorkflowRunCard;
use caudra_agent::{History, TaskCard};
use caudra_providers::Message;
use caudra_storage::media::MediaStore;
use caudra_storage::{StateDir, paths};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::child_work::unknown_task;
use crate::dispatch::ext_response;
use crate::errors::{internal, invalid_params, invalid_target, parse_params};
use crate::outbound::Caller;
use crate::server::Server;
use crate::translate;

/// Sends a running agent task a message, or with `interrupt` replaces its
/// current turn with one, as the `task_control` tool's guide does.
pub(crate) const TASK_GUIDE: &str = "_caudra/task/guide";
pub(crate) const TASK_LIST: &str = "_caudra/task/list";
pub(crate) const TASK_TRANSCRIPT: &str = "_caudra/task/transcript";
/// How many messages of a task's transcript one page shows.
const TRANSCRIPT_PAGE_MESSAGES: usize = 50;
pub(crate) const CURSOR_PAST_END: &str = "cursor is past the end of the task's transcript";

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Guide {
    session_id: SessionId,
    task_id: String,
    message: String,
    #[serde(default)]
    interrupt: bool,
}

/// What a guide answers: the task as it stood, and whether the guidance
/// waits for its next step or replaces its current turn.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Guided {
    task_id: String,
    state: String,
    guidance: Guidance,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Guidance {
    Queued,
    Replacing,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionTasks {
    session_id: SessionId,
}

/// A session's tasks, running and recently settled, each naming the task
/// that started it in `owner`, and its workflow runs with their phases and
/// budgets.
#[derive(Serialize)]
struct TaskList {
    tasks: Vec<TaskCard>,
    workflows: Vec<WorkflowRunCard>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct TranscriptRequest {
    session_id: SessionId,
    task_id: String,
    /// The first message the page shows; the start when absent.
    #[serde(default)]
    cursor: usize,
}

/// A page of the transcript the task's latest invocation last saved, as
/// `session/load` shows a conversation.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TranscriptPage {
    task_id: String,
    invocation_id: String,
    updates: Vec<SessionUpdate>,
    next_cursor: Option<usize>,
}

impl Server {
    /// Answered once the task's queue holds the guidance. Every structured
    /// connection attached to the session hears it as `task_guidance_queued`,
    /// as it hears the model's.
    pub(crate) fn guide_task(&self, caller: Caller, raw: &Value) {
        let guide = match parse_params::<Guide>(raw) {
            Ok(guide) => guide,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let state = match self.attached(&guide.session_id, caller.connection) {
            Ok(state) => state,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let guiding = state
            .handle
            .guide_task(guide.task_id, guide.message, guide.interrupt);
        let outbound = state.outbound.clone();
        smol::spawn(async move {
            let result = match guiding.await {
                Ok(card) => ext_response(&Guided {
                    task_id: card.task_id,
                    state: card.state,
                    guidance: match guide.interrupt {
                        true => Guidance::Replacing,
                        false => Guidance::Queued,
                    },
                }),
                Err(error) => Err(refusal(error)),
            };
            outbound.reply(caller, result);
        })
        .detach();
    }

    pub(crate) fn list_tasks(&self, caller: Caller, raw: &Value) {
        let result = parse_params::<SessionTasks>(raw).and_then(|target| {
            let handle = &self.attached(&target.session_id, caller.connection)?.handle;
            let tasks = handle
                .background
                .as_ref()
                .map(BackgroundTasks::list)
                .unwrap_or_default();
            let workflows = handle.workflow.as_ref().map_or_else(Vec::new, |workflow| {
                workflow
                    .state()
                    .runs
                    .iter()
                    .map(WorkflowRunCard::from)
                    .collect()
            });
            ext_response(&TaskList { tasks, workflows })
        });
        self.respond(caller, result);
    }

    pub(crate) fn task_transcript(&self, caller: Caller, raw: &Value) {
        let request = match parse_params::<TranscriptRequest>(raw) {
            Ok(request) => request,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let state = match self.attached(&request.session_id, caller.connection) {
            Ok(state) => state,
            Err(error) => return self.respond(caller, Err(error)),
        };
        let Some(background) = state.handle.background.clone() else {
            return self.respond(caller, Err(unknown_task(&request.task_id)));
        };
        let registry = Arc::clone(&state.runtime.registry);
        let cwd = state.cwd.clone();
        let storage = state.handle.state_dir.clone();
        let outbound = state.outbound.clone();
        smol::spawn(async move {
            let result = async {
                let card = background
                    .status_async(&request.task_id)
                    .await
                    .map_err(|_| unknown_task(&request.task_id))?;
                let messages = background
                    .transcript(&card.invocation_id)
                    .await
                    .map_err(|error| internal(&error))?
                    .unwrap_or_default();
                let (updates, next_cursor) = smol::unblock(move || {
                    transcript_page(&registry, messages, request.cursor, &cwd, &storage)
                })
                .await?;
                ext_response(&TranscriptPage {
                    task_id: card.task_id,
                    invocation_id: card.invocation_id,
                    updates,
                    next_cursor,
                })
            }
            .await;
            outbound.reply(caller, result);
        })
        .detach();
    }
}

fn refusal(error: GuideError) -> AcpError {
    match error {
        GuideError::Empty | GuideError::TooLarge => invalid_params(&error),
        GuideError::UnknownTask(task_id) => unknown_task(&task_id),
        GuideError::Refused(reason) => invalid_target(&reason),
    }
}

/// The updates showing `messages` from `cursor` on, at most a page of them,
/// and where the next page starts. The messages before `cursor` are replayed
/// but not shown, so a result names the call it answers.
fn transcript_page(
    registry: &ToolRegistry,
    mut messages: Vec<Message>,
    cursor: usize,
    cwd: &Path,
    storage: &StateDir,
) -> Result<(Vec<SessionUpdate>, Option<usize>), AcpError> {
    if cursor > messages.len() {
        return Err(invalid_params(CURSOR_PAST_END));
    }
    let end = cursor
        .saturating_add(TRANSCRIPT_PAGE_MESSAGES)
        .min(messages.len());
    let next_cursor = (end < messages.len()).then_some(end);
    messages.truncate(end);
    let updates = translate::replay_history_from(
        registry,
        &History::new(messages),
        cwd,
        paths::home().as_deref(),
        Some(&MediaStore::new(storage)),
        cursor,
    );
    Ok((updates, next_cursor))
}

#[cfg(test)]
mod tests {
    use agent_client_protocol_schema::v1::ErrorCode;
    use caudra_providers::{ContentBlock, Role};
    use caudra_storage::background::{JobKind, JobOwner};
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::child_work::UNKNOWN_TASK;
    use crate::test_support::{
        FIXTURE_MESSAGE_ID, FIXTURE_SESSION_ID, PROMPT_ID, TestServer, web_fixture,
    };

    const TASK: &str = "task-7";
    const INVOCATION: &str = "invocation-7";
    const PARENT_INVOCATION: &str = "invocation-3";
    const GUIDANCE: &str = "Also cover the error path.";
    const REPORT: &str = "Found the flaky test.";
    const LABEL: &str = "Fix the flaky test";
    const CALL: &str = "call-7";
    const REPLY: &str = "Done.";
    const RUN_ID: &str = "run-1";
    const PHASE: &str = "Review";
    const RUNNING: &str = "running";
    const MODE: &str = "build";
    const MAX_GUIDANCE_BYTES: usize = 128 * 1024;

    fn request(method: &str, params: Value) -> Value {
        json!({"jsonrpc": "2.0", "id": PROMPT_ID, "method": method, "params": params})
    }

    #[test_case(" \n ", GuideError::Empty.to_string() ; "an_empty_message")]
    #[test_case(&"x".repeat(MAX_GUIDANCE_BYTES + 1), GuideError::TooLarge.to_string() ; "an_oversized_message")]
    fn guidance_without_a_fitting_message_is_refused(message: &str, expected: String) {
        let mut test = TestServer::with_session();
        let sid = test.sid.clone();

        test.server.handle_message(request(
            TASK_GUIDE,
            json!({"sessionId": sid, "taskId": TASK, "message": message}),
        ));

        let refused = test.awaited_message();
        assert_eq!(
            refused["error"]["code"],
            json!(i32::from(ErrorCode::InvalidParams))
        );
        assert_eq!(refused["error"]["data"], expected);
    }

    /// A session that runs no tasks knows none of them by id.
    #[test_case(TASK_GUIDE, json!({"taskId": TASK, "message": GUIDANCE}) ; "guide")]
    #[test_case(TASK_TRANSCRIPT, json!({"taskId": TASK}) ; "transcript")]
    fn a_task_the_session_never_ran_is_unknown(method: &str, mut params: Value) {
        let mut test = TestServer::with_session();
        params["sessionId"] = json!(test.sid);

        test.server.handle_message(request(method, params));

        let refused = test.awaited_message();
        let message = refused["error"]["message"].as_str().unwrap();
        assert!(message.starts_with(UNKNOWN_TASK), "{refused}");
    }

    #[test]
    fn a_session_without_tasks_lists_none() {
        let mut test = TestServer::with_session();
        let sid = test.sid.clone();

        test.server
            .handle_message(request(TASK_LIST, json!({"sessionId": sid})));

        let listed = test.next_message();
        assert_eq!(listed["result"], json!({"tasks": [], "workflows": []}));
    }

    fn assistant(text: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text { text: text.into() }],
            ..Default::default()
        }
    }

    fn said(update: &SessionUpdate) -> Option<String> {
        let value = serde_json::to_value(update).unwrap();
        value["content"]["text"].as_str().map(str::to_owned)
    }

    /// A long transcript reads in pages that each start where the last
    /// ended, together showing every message once.
    #[test]
    fn a_long_transcript_reads_in_pages() {
        let messages: Vec<Message> = (0..TRANSCRIPT_PAGE_MESSAGES + 3)
            .map(|index| assistant(&index.to_string()))
            .collect();
        let registry = ToolRegistry::new();
        let storage = TempDir::new().unwrap();
        let storage = StateDir::from_path(storage.path().to_path_buf());
        let cwd = Path::new("/");

        let (first, next) = transcript_page(&registry, messages.clone(), 0, cwd, &storage).unwrap();
        let (rest, last) =
            transcript_page(&registry, messages.clone(), next.unwrap(), cwd, &storage).unwrap();

        assert_eq!(next, Some(TRANSCRIPT_PAGE_MESSAGES));
        assert_eq!(last, None);
        let shown: Vec<String> = first.iter().chain(&rest).filter_map(said).collect();
        let expected: Vec<String> = (0..messages.len()).map(|index| index.to_string()).collect();
        assert_eq!(shown, expected);
        let past = transcript_page(
            &registry,
            messages.clone(),
            messages.len() + 1,
            cwd,
            &storage,
        );
        assert_eq!(past.unwrap_err().data, Some(json!(CURSOR_PAST_END)));
    }

    fn agent_card() -> TaskCard {
        TaskCard {
            kind: JobKind::Agent,
            owner: JobOwner::Child {
                invocation_id: PARENT_INVOCATION.into(),
            },
            shell: None,
            task_id: TASK.into(),
            invocation_id: INVOCATION.into(),
            call_id: CALL.into(),
            root_call_id: CALL.into(),
            label: LABEL.into(),
            state: RUNNING.into(),
            background: true,
            mode: MODE.into(),
            generation: 1,
            created_at: 1_700_000_000,
            updated_at: 1_700_000_060,
            result: None,
            output_ref: None,
            result_preview: None,
            result_truncated: false,
            reports: vec![REPORT.into()],
            reports_truncated: false,
            duration_ms: None,
        }
    }

    fn workflow_card() -> WorkflowRunCard {
        serde_json::from_value(json!({
            "run_id": RUN_ID,
            "display_name": "Review the release",
            "workflow_name": "release-review",
            "status": "active",
            "phase": PHASE,
            "phases": ["Plan", PHASE],
            "phase_history": [{"title": "Plan", "started_at": 1_700_000_000}, {"title": PHASE, "started_at": 1_700_000_030}],
            "agent_budget": 8,
            "usage": {"agents_admitted": 3, "tokens_used": 120_000},
            "roster": [],
            "logs": [{"at": 1_700_000_031, "message": "Reviewing 3 changes"}],
            "created_at": 1_700_000_000,
            "updated_at": 1_700_000_031,
        }))
        .unwrap()
    }

    /// What the web client parses for each task method: what it sends and
    /// what it is answered.
    #[test]
    fn task_methods_speak_what_the_web_client_reads() {
        let session_id = SessionId::from(FIXTURE_SESSION_ID);
        web_fixture(
            "task-guide",
            &json!(Guide {
                session_id: session_id.clone(),
                task_id: TASK.into(),
                message: GUIDANCE.into(),
                interrupt: true,
            }),
        );
        web_fixture(
            "task-guide-result",
            &json!(Guided {
                task_id: TASK.into(),
                state: RUNNING.into(),
                guidance: Guidance::Replacing,
            }),
        );
        web_fixture(
            "task-list",
            &json!(SessionTasks {
                session_id: session_id.clone(),
            }),
        );
        web_fixture(
            "task-list-result",
            &json!(TaskList {
                tasks: vec![agent_card()],
                workflows: vec![workflow_card()],
            }),
        );
        web_fixture(
            "task-transcript",
            &json!(TranscriptRequest {
                session_id,
                task_id: TASK.into(),
                cursor: TRANSCRIPT_PAGE_MESSAGES,
            }),
        );
        let registry = ToolRegistry::new();
        let storage = TempDir::new().unwrap();
        let (updates, next_cursor) = transcript_page(
            &registry,
            vec![Message::user(GUIDANCE.into()), assistant(REPLY)],
            0,
            Path::new("/"),
            &StateDir::from_path(storage.path().to_path_buf()),
        )
        .unwrap();
        let mut page = json!(TranscriptPage {
            task_id: TASK.into(),
            invocation_id: INVOCATION.into(),
            updates,
            next_cursor,
        });
        for update in page["updates"].as_array_mut().unwrap() {
            update["messageId"] = json!(FIXTURE_MESSAGE_ID);
        }
        web_fixture("task-transcript-result", &page);
    }
}
