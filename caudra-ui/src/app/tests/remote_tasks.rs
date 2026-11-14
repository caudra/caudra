//! R-4CTASKARCHIVE: a remote tab reads its host's task archive, shell commands and their output,
//! and stops them, as the host's own tab does.

use caudra_agent::background::{ShellOutputView, TaskHistoryPage};
use caudra_agent::native::{
    RemoteTaskHost, RemoteTasks, ShellOutputRead, WireSessionWork, WireShellKept, WireShellView,
    WireTaskSections,
};
use caudra_agent::session::control::{
    ControlError, TaskControl, TaskFuture, TaskOperation, TaskTarget,
};
use caudra_agent::types::TextOutput;
use caudra_agent::{AgentConfig, SnapshotLine, TaskCard};
use caudra_storage::background::{
    BackgroundCursor, MAX_HISTORY_PAGE, StoredTranscript, TaskRecord, TranscriptWrite,
};
use caudra_storage::sessions::{RuntimeRetry, SessionDatabase};
use caudra_storage::shell_history::{
    ShellExecutionOwner, ShellExecutionRecord, ShellExecutionState,
};
use futures_lite::future::Boxed;
use serde_json::json;
use test_case::test_case;

use super::remote_tab::{Linked, within};
use super::*;
use crate::components::shell_modal::{ShellModalAction, ShellStop};

const TASK_PREFIX: &str = "archived-task";
const HISTORY_TEXT: &str = "Inspect the archived implementation";
const SUCCEEDED: &str = "succeeded";
const EXECUTION: &str = "settled-command";
const COMMAND: &str = "cargo build";
const KEPT: &str = "Finished dev profile";
const LIVE: &str = "running-command";
const LINE: &str = "Compiling caudra";
const UNASKED: &str = "the host answers only output reads";
const FOLLOWED_WRONG: &str =
    "a remote tab reads a command's output once a tick, only while its details show it";
const HELD: &str = "held-task";
const UNWOKEN: &str = "a remote tab must wake and show its host's tasks once they change";
const DIVERGED: &str = "the remote tab must show the host's tasks as the host's tab does";
const UNSETTLED: &str = "the host's tab never read its own tasks";

#[derive(Clone, Copy, Debug)]
enum Read {
    Archive,
    Status,
    Transcript,
    Shells,
    ShellStop,
}

/// A host that answers every read of a running command's output at once, telling `asked`.
pub(super) struct Following(pub(super) flume::Sender<String>);

impl TaskControl for Following {
    fn task_control(&self, _: TaskTarget, _: TaskOperation) -> TaskFuture {
        Box::pin(async { Err(ControlError::Failed(UNASKED.into())) })
    }
}

impl RemoteTaskHost for Following {
    fn page(&self, _: Option<BackgroundCursor>) -> Boxed<Result<TaskHistoryPage, String>> {
        Box::pin(async { Err(UNASKED.to_owned()) })
    }

    fn status(&self, _: String) -> Boxed<Result<TaskCard, String>> {
        Box::pin(async { Err(UNASKED.to_owned()) })
    }

    fn transcript(&self, _: String) -> Boxed<Result<Option<Vec<Message>>, String>> {
        Box::pin(async { Err(UNASKED.to_owned()) })
    }

    fn shell_output(&self, execution_id: String) -> Boxed<Result<ShellOutputRead, String>> {
        let _ = self.0.send(execution_id);
        Box::pin(async {
            Ok(ShellOutputRead::Live(vec![SnapshotLine::plain(
                LINE.into(),
            )]))
        })
    }

    fn stop_shell(&self, _: String) -> Boxed<Result<(), String>> {
        Box::pin(async { Err(UNASKED.to_owned()) })
    }
}

fn oldest() -> String {
    format!("{TASK_PREFIX}-0")
}

/// Keeps a full archive page of settled tasks and one more, and a settled shell command with its
/// output, for `app`'s session to open with.
fn settled_record(id: &str, sequence: u64) -> TaskRecord {
    TaskRecord {
        payload: Default::default(),
        owner: Default::default(),
        created_at: 1,
        updated_at: 1,
        sequence,
        task_id: id.to_owned(),
        invocation_id: id.to_owned(),
        root_call_id: id.to_owned(),
        generation: 1,
        state: SUCCEEDED.into(),
        background: false,
        receipt_accepted: true,
        mode: "build".into(),
        request: json!({"call_id": id, "label": id}),
        outcome: Some(json!({"success": true})),
        output_ref: None,
        spec: json!({}),
        events: Vec::new(),
    }
}

fn archive(app: &App) {
    app.storage_writer
        .save_sync(Arc::clone(&app.state.session))
        .unwrap();
    let session = app.state.session.id;
    let database = SessionDatabase::open(&app.storage).unwrap();
    let retry = RuntimeRetry::new(None, &|| false);
    for index in 0..=MAX_HISTORY_PAGE {
        let id = format!("{TASK_PREFIX}-{index}");
        let history = vec![Message::user(format!("{HISTORY_TEXT} {index}"))];
        let record = settled_record(&id, index as u64 + 1);
        let transcript = StoredTranscript::new(&json!(history).to_string()).unwrap();
        database
            .save_background_task_runtime(
                session,
                &record,
                &TranscriptWrite::Save(transcript),
                &retry,
            )
            .unwrap();
    }
    let shell = shell_record(EXECUTION, ShellExecutionState::Succeeded);
    let output = serde_json::to_value(ToolOutput::Plain(TextOutput::from(KEPT))).unwrap();
    database
        .save_shell_execution_runtime(session, &shell, Some(&output), &retry)
        .unwrap();
}

fn shell_record(execution_id: &str, state: ShellExecutionState) -> ShellExecutionRecord {
    ShellExecutionRecord {
        execution_id: execution_id.into(),
        owner: ShellExecutionOwner::default(),
        call_id: execution_id.into(),
        command: COMMAND.into(),
        command_truncated: false,
        workdir: ".".into(),
        remote: Some(false),
        timeout_ms: None,
        created_at_ms: 1,
        finished_at_ms: None,
        state,
        started: true,
        reason: None,
        eta: None,
    }
}

fn card_ids(app: &App) -> Vec<String> {
    app.task_history_cards()
        .into_iter()
        .map(|card| card.task_id)
        .collect()
}

/// Polls `app`'s task reads until `done` holds of it.
fn read_until(app: &mut App, mut done: impl FnMut(&App) -> bool) -> bool {
    within(|| {
        let _ = app.poll_task_history();
        let _ = app.poll_task_controls();
        let _ = app.poll_shells();
        done(app)
    })
}

/// What `app` shows once it read `read` of its session's tasks, and whether it got that far.
fn shown(app: &mut App, read: Read) -> (String, bool) {
    app.tasks_browse();
    let paged = read_until(app, |app| !app.task_history_pending())
        && app.task_history_cards().len() == MAX_HISTORY_PAGE;
    match read {
        Read::Archive => {
            let first = card_ids(app);
            app.load_task_history(true);
            let older = read_until(app, |app| !app.task_history_pending())
                && card_ids(app).contains(&oldest())
                && !first.contains(&oldest());
            (format!("{:?}", (first, card_ids(app))), paged && older)
        }
        Read::Status => {
            app.load_task_status(&oldest());
            let selected = read_until(app, |app| {
                app.task_picker.selected_id().as_deref() == Some(oldest().as_str())
            });
            let card = app
                .task_history_cards()
                .into_iter()
                .find(|card| card.task_id == oldest());
            (format!("{card:?}"), paged && selected)
        }
        Read::Transcript => {
            app.load_task_status(&oldest());
            read_until(app, |app| {
                app.task_picker.selected_id().as_deref() == Some(oldest().as_str())
            });
            app.preview_task(&oldest());
            let opened = read_until(app, |app| app.chats.len() == 2);
            let text = app.chats[app.active_chat]
                .message_at(0)
                .map(|message| message.text.clone());
            (format!("{text:?}"), paged && opened)
        }
        Read::Shells => {
            let found = app.show_shell(EXECUTION);
            let output = |app: &App| {
                app.session_tasks().and_then(|tasks| {
                    tasks
                        .shells_snapshot()
                        .executions
                        .iter()
                        .find(|view| view.record.execution_id == EXECUTION)
                        .map(|view| (view.record.clone(), view.output.clone()))
                })
            };
            let kept = read_until(app, |app| {
                matches!(output(app), Some((_, ShellOutputView::Kept(_))))
            });
            let shown = output(app).map(|(record, output)| match output {
                ShellOutputView::Kept(kept) => (record, Some(kept)),
                _ => (record, None),
            });
            (format!("{shown:?}"), found && kept)
        }
        Read::ShellStop => {
            app.shells_browse();
            let _ = app.handle_shell_modal_action(ShellModalAction::Stop(ShellStop::Foreground(
                EXECUTION.into(),
            )));
            let flashed = read_until(app, |app| app.status_bar.flash_text().is_some());
            (
                format!("{:?}", app.status_bar.flash_text()),
                paged && flashed,
            )
        }
    }
}

#[test_case(Read::Archive ; "archive_pages")]
#[test_case(Read::Status ; "status")]
#[test_case(Read::Transcript ; "transcript")]
#[test_case(Read::Shells ; "shells_and_their_output")]
#[test_case(Read::ShellStop ; "shell_stop")]
fn a_remote_tab_reads_its_hosts_tasks_as_the_hosts_tab_does(read: Read) {
    let mut app = test_app();
    archive(&app);
    let config = AgentConfig {
        generate_titles: false,
        summarize_memory: false,
        ..AgentConfig::default()
    };
    let mut linked = Linked::open_with(
        &mut app,
        &config,
        |tab| tab.without_background = false,
        |_| {},
    );

    let (locally, settled) = shown(&mut app, read);
    let (remotely, _) = shown(&mut linked.remote_app, read);
    linked.close();

    assert!(settled, "{UNSETTLED}");
    assert_eq!(remotely, locally, "{DIVERGED}");
}

#[test]
fn a_remote_tab_wakes_once_its_hosts_tasks_change() {
    let mut app = test_app();
    let config = AgentConfig {
        generate_titles: false,
        summarize_memory: false,
        ..AgentConfig::default()
    };
    let linked = Linked::open_with(
        &mut app,
        &config,
        |tab| tab.without_background = false,
        |_| {},
    );
    let wake = linked.remote.background_wake().cloned();
    let first = wake
        .as_ref()
        .is_some_and(|wake| within(|| wake.try_recv().is_ok()));

    let sequence = linked.local.background().unwrap().snapshot().revision() + 1;
    linked
        .local
        .background()
        .unwrap()
        .hold_for_test(settled_record(HELD, sequence));
    let woken = wake.is_some_and(|wake| within(|| wake.try_recv().is_ok()));
    let shown = within(|| {
        linked
            .remote_app
            .session_tasks()
            .is_some_and(|tasks| tasks.resident_status(HELD).is_some())
    });
    linked.close();

    assert!(first && woken && shown, "{UNWOKEN}");
}

/// Ticks `app` once, answering whether the tick read the running command's output from the host,
/// whose answer it waits for.
fn read_on_tick(app: &mut App, asked: &flume::Receiver<String>) -> bool {
    let landed = app.remote_tasks.as_ref().map(RemoteTasks::listen);
    let _ = app.poll_shells();
    let read = asked.try_recv().is_ok_and(|id| id == LIVE);
    if read && let Some(landed) = landed {
        smol::block_on(landed);
    }
    read
}

#[test]
fn a_remote_tab_reads_a_running_commands_output_only_while_its_details_show_it() {
    let mut app = test_app();
    let (asking, asked) = flume::unbounded();
    let sections = WireTaskSections {
        revision: 1,
        generation: 1,
        active: 0,
        work: WireSessionWork {
            running: false,
            settling: false,
            unavailable: false,
        },
        cards: Vec::new(),
        resident: Vec::new(),
        shells: vec![WireShellView {
            record: shell_record(LIVE, ShellExecutionState::Running),
            output: WireShellKept::Live,
            history_error: None,
        }],
        shell_jobs: Vec::new(),
    };
    app.remote_tasks = Some(RemoteTasks::new(
        app.state.session.id,
        Arc::new(Following(asking)),
        sections,
    ));

    let mut reads = vec![read_on_tick(&mut app, &asked)];
    app.shells_browse();
    reads.push(read_on_tick(&mut app, &asked));
    assert!(app.show_shell(LIVE), "{FOLLOWED_WRONG}");
    for _ in 0..3 {
        reads.push(read_on_tick(&mut app, &asked));
    }
    app.shell_modal.close();
    reads.push(read_on_tick(&mut app, &asked));

    assert_eq!(
        reads,
        [false, false, true, true, true, false],
        "{FOLLOWED_WRONG}"
    );
}
