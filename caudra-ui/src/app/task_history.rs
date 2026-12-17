use std::collections::HashSet;
use std::path::{Path, PathBuf};

use caudra_agent::notice::Conversation;
use caudra_agent::{TaskCard, Tracked, background::TaskHistoryPage};
use caudra_storage::{
    background::{BackgroundCursor, JobKind},
    id::SessionId,
};

use crate::chat::{Chat, attach_card_decisions, decision_inserts, interleaved_history_to_display};
use crate::components::DisplayMessage;
use crate::repaint::Dirty;

use super::App;
use super::decisions::load_engine_decisions;
use super::session_tasks::SessionTasks;
use super::tasks::{MAIN_TASK_ID, TaskOutcome};

type HistoryLoad<T> = smol::Task<Result<T, String>>;

struct ArchivedChat {
    card: TaskCard,
    messages: Vec<DisplayMessage>,
    restore: Vec<caudra_lua::RestoreItem>,
}

#[derive(Default)]
pub(super) struct TaskHistory {
    owner: Option<(SessionId, u64)>,
    cards: Tracked<Vec<TaskCard>>,
    next: Option<BackgroundCursor>,
    page: Option<HistoryLoad<TaskHistoryPage>>,
    detail: Tracked<Option<TaskCard>>,
    /// The runtime revision a resident `detail` was read at.
    detail_revision: Option<u64>,
    detail_request: Option<(String, HistoryLoad<TaskCard>)>,
    detail_requested: Option<String>,
    lookup: Option<(Option<String>, HistoryLoad<TaskCard>)>,
    transcript: Option<(String, String, HistoryLoad<ArchivedChat>)>,
    cached_chat: Option<String>,
}

impl TaskHistory {
    pub(super) fn cancel_transcript(&mut self) {
        self.transcript = None;
    }

    fn bind(&mut self, runtime: SessionTasks<'_>) {
        let owner = (runtime.session_id(), runtime.generation());
        if self.owner != Some(owner) {
            let cached_chat = self
                .owner
                .filter(|(session, _)| *session == owner.0)
                .and_then(|_| self.cached_chat.take());
            *self = Self {
                owner: Some(owner),
                cached_chat,
                ..Default::default()
            };
        }
    }

    fn bound_to(&self, runtime: SessionTasks<'_>) -> bool {
        self.owner == Some((runtime.session_id(), runtime.generation()))
    }

    /// Moves whenever anything [`Self::cards`] merges in does.
    pub(super) fn stamps(&self) -> [u64; 2] {
        [self.cards.stamp(), self.detail.stamp()]
    }

    pub(super) fn cards(&self, runtime: SessionTasks<'_>) -> Vec<TaskCard> {
        let mut cards = runtime.list();
        if !self.bound_to(runtime) {
            return cards;
        }
        let listed: HashSet<String> = cards.iter().map(|card| card.task_id.clone()).collect();
        cards.extend(
            self.cards
                .iter()
                .filter(|card| !listed.contains(&card.task_id))
                .cloned(),
        );
        if let Some(detail) = self.detail.as_ref() {
            if let Some(card) = cards.iter_mut().find(|card| card.task_id == detail.task_id) {
                if refined_by(card, detail) {
                    card.clone_from(detail);
                }
            } else {
                cards.push(detail.clone());
            }
        }
        cards
    }

    /// The card [`Self::cards`] lists first for `task_id`, without copying the
    /// rest.
    fn card(&self, runtime: SessionTasks<'_>, task_id: &str) -> Option<TaskCard> {
        let snapshot = runtime.snapshot();
        let listed = snapshot.card(task_id);
        if !self.bound_to(runtime) {
            return listed.cloned();
        }
        let card = listed.or_else(|| self.cards.iter().find(|card| card.task_id == task_id));
        let detail = self
            .detail
            .as_ref()
            .filter(|detail| detail.task_id == task_id);
        match (card, detail) {
            (Some(card), Some(detail)) if refined_by(card, detail) => Some(detail.clone()),
            (None, Some(detail)) => Some(detail.clone()),
            (card, _) => card.cloned(),
        }
    }
}

/// Whether `detail` is the full read of the same run `card` summarizes.
fn refined_by(card: &TaskCard, detail: &TaskCard) -> bool {
    card.invocation_id == detail.invocation_id
        && card.state == detail.state
        && card.updated_at <= detail.updated_at
}

impl App {
    pub(super) fn load_archived_chat(&mut self, id: &str) -> bool {
        let Some(runtime) = self.session_tasks().map(SessionTasks::held) else {
            return false;
        };
        let runtime = runtime.view();
        let Some(card) = self
            .task_history
            .card(runtime, id)
            .filter(|card| card.kind == JobKind::Agent && !card.active())
        else {
            return false;
        };
        self.task_history.bind(runtime);
        let focus = self.chats[self.active_chat]
            .task_id()
            .map_or(MAIN_TASK_ID, |id| id.as_ref())
            .to_owned();
        let outputs = self.state.session.tool_outputs().clone();
        let lines = self.ui_config.tool_output_lines;
        let reminders = self.ui_config.show_reminders;
        let root = PathBuf::from(&self.state.session.cwd);
        let decisions = self
            .ui_config
            .show_decisions
            .then(|| (self.storage.clone(), self.state.session.id));
        let task_id = id.to_owned();
        let transcript = runtime.transcript(card.invocation_id.clone());
        self.task_history.transcript = Some((
            id.to_owned(),
            focus,
            smol::spawn(async move {
                let history = transcript.await?.unwrap_or_default();
                smol::unblock(move || {
                    let items = crate::history_items(&history);
                    let rows = decisions
                        .map(|(storage, session_id)| load_engine_decisions(&storage, session_id))
                        .unwrap_or_default();
                    let restored = decision_inserts(
                        &items,
                        rows.iter()
                            .filter(|row| row.agent.as_deref() == Some(task_id.as_str())),
                    );
                    let (mut messages, restore) = interleaved_history_to_display(
                        &items,
                        &outputs,
                        &lines,
                        reminders,
                        Conversation::Task,
                        restored.rows,
                        restored.turns,
                        &root,
                    );
                    attach_card_decisions(
                        &mut messages,
                        restored.cards.into_iter().map(|(_, decision)| decision),
                    );
                    Ok(ArchivedChat {
                        card,
                        messages,
                        restore,
                    })
                })
                .await
            }),
        ));
        true
    }

    pub(super) fn load_task_status(&mut self, id: &str) {
        let Some(runtime) = self.session_tasks().map(SessionTasks::held) else {
            return;
        };
        let status = runtime.view().status(id.to_owned());
        self.task_history.bind(runtime.view());
        self.task_history.lookup = Some((self.task_picker.selected_id(), smol::spawn(status)));
    }

    /// Whether a read of the task archive is still out.
    #[cfg(test)]
    pub(super) fn task_history_pending(&self) -> bool {
        self.task_history.page.is_some()
            || self.task_history.lookup.is_some()
            || self.task_history.detail_request.is_some()
            || self.task_history.transcript.is_some()
    }

    pub(super) fn task_history_cards(&self) -> Vec<TaskCard> {
        self.session_tasks()
            .map(|runtime| self.task_history.cards(runtime))
            .unwrap_or_default()
    }

    pub(super) fn load_task_history(&mut self, older: bool) {
        let Some(runtime) = self.session_tasks().map(SessionTasks::held) else {
            return;
        };
        self.task_history.bind(runtime.view());
        if self.task_history.page.is_some() {
            return;
        }
        let before = if older {
            let Some(cursor) = self.task_history.next.clone() else {
                return;
            };
            Some(cursor)
        } else {
            None
        };
        self.task_history.page = Some(smol::spawn(runtime.view().history_page(before)));
    }

    pub(super) fn poll_task_history(&mut self) -> Dirty {
        let Some(held) = self.session_tasks().map(SessionTasks::held) else {
            return Dirty::NO;
        };
        let runtime = held.view();
        self.task_history.bind(runtime);
        let mut dirty = Dirty::NO;
        if self
            .task_history
            .transcript
            .as_ref()
            .is_some_and(|(_, _, task)| task.is_finished())
        {
            let Some((id, focus, task)) = self.task_history.transcript.take() else {
                return dirty;
            };
            let result = smol::block_on(task);
            let current_focus = self.chats[self.active_chat]
                .task_id()
                .map_or(MAIN_TASK_ID, |id| id.as_ref());
            if current_focus == focus
                && (!self.task_picker.is_open()
                    || self.task_picker.selected_id().as_deref() == Some(&id))
            {
                match result {
                    Ok(loaded)
                        if !runtime.resident_status(&id).is_some_and(|card| {
                            card.active() || card.invocation_id != loaded.card.invocation_id
                        }) =>
                    {
                        let mut chat = Chat::subagent(
                            &id,
                            loaded.card.label.clone(),
                            Path::new(&self.state.session.cwd),
                            self.ui_config.clone(),
                            self.lua_event_handle.clone(),
                        );
                        chat.set_parent_tool_use_id(loaded.card.call_id.clone());
                        chat.set_restore_channel(self.restore_event_tx.clone());
                        chat.load_messages(loaded.messages);
                        let outcome = match loaded.card.state.as_str() {
                            "succeeded" => TaskOutcome::Done,
                            "cancelled" => TaskOutcome::Killed,
                            _ => TaskOutcome::Error,
                        };
                        chat.mark_finished(outcome, &loaded.card.state);
                        self.leave_active_chat();
                        let slot = self
                            .chats
                            .iter()
                            .position(|chat| chat.task_id().is_some_and(|task| task.as_ref() == id))
                            .or_else(|| {
                                self.task_history.cached_chat.as_ref().and_then(|cached| {
                                    self.chats.iter().position(|chat| {
                                        chat.task_id().is_some_and(|task| task.as_ref() == cached)
                                            && chat.is_finished()
                                            && runtime.resident_status(cached).is_none()
                                    })
                                })
                            });
                        self.active_chat = if let Some(slot) = slot {
                            if let Some(previous) = self.chats[slot].task_id() {
                                self.chat_index.remove(previous.as_ref());
                            }
                            self.chats[slot] = chat;
                            slot
                        } else {
                            self.chats.push(chat);
                            self.chats.len() - 1
                        };
                        self.land_archived_jump(&id);
                        self.task_history.cached_chat = Some(id);
                        *self.task_history.detail = Some(loaded.card);
                        self.sync_todo_panel();
                        self.fire_restore_items(loaded.restore);
                    }
                    Ok(_) => {}
                    Err(error) => self.flash(error),
                }
                dirty = Dirty::YES;
            }
        }
        if self
            .task_history
            .lookup
            .as_ref()
            .is_some_and(|(_, task)| task.is_finished())
        {
            let Some((selection, task)) = self.task_history.lookup.take() else {
                return dirty;
            };
            let result = smol::block_on(task);
            if self.task_picker.is_open() && self.task_picker.selected_id() == selection {
                match result {
                    Ok(card) => {
                        let id = card.task_id.clone();
                        let shell = card.kind == JobKind::Shell;
                        *self.task_history.detail = Some(card);
                        if shell {
                            self.show_shell(&id);
                        } else {
                            dirty |= self.refresh_task_picker();
                            self.task_picker.select(&id);
                        }
                    }
                    Err(error) => self.flash(error),
                }
                dirty = Dirty::YES;
            }
        }
        if self
            .task_history
            .page
            .as_ref()
            .is_some_and(smol::Task::is_finished)
        {
            let Some(page) = self.task_history.page.take() else {
                return dirty;
            };
            match smol::block_on(page) {
                Ok(page) => {
                    *self.task_history.cards = page.tasks;
                    self.task_history.next = page.next;
                }
                Err(error) => self.flash(error),
            }
            dirty = Dirty::YES;
        }
        let selected = if self.task_picker.is_open() {
            self.task_picker.selected_id()
        } else if self.shell_modal.is_open() {
            self.shell_modal.selected_id()
        } else {
            None
        };
        if selected != self.task_history.detail_requested {
            self.task_history.detail_requested = None;
        }
        if self
            .task_history
            .detail_request
            .as_ref()
            .is_some_and(|(_, task)| task.is_finished())
        {
            let Some((id, task)) = self.task_history.detail_request.take() else {
                return dirty;
            };
            let result = smol::block_on(task);
            if selected.as_ref() == Some(&id) {
                match result {
                    Ok(card) => *self.task_history.detail = Some(card),
                    Err(error) => self.flash(error),
                }
                dirty = Dirty::YES;
            }
        }
        if let Some(id) = selected
            && let Some(card) = self.task_history.card(runtime, &id)
        {
            let revision = runtime.snapshot().revision();
            let read = self.task_history.detail_revision == Some(revision)
                && self.task_history.detail.as_ref().is_some_and(|detail| {
                    detail.task_id == id && detail.invocation_id == card.invocation_id
                });
            if read {
                return dirty | self.refresh_task_picker();
            }
            if let Some(detail) = runtime.resident_invocation_status(&id, &card.invocation_id) {
                if self.task_history.detail.as_ref() != Some(&detail) {
                    *self.task_history.detail = Some(detail);
                }
                self.task_history.detail_revision = Some(revision);
                return dirty | self.refresh_task_picker();
            }
            let loaded = self.task_history.detail.as_ref().is_some_and(|detail| {
                detail.task_id == id
                    && detail.invocation_id == card.invocation_id
                    && detail.state == card.state
                    && detail.updated_at >= card.updated_at
            });
            let loading = self
                .task_history
                .detail_request
                .as_ref()
                .is_some_and(|(pending, _)| pending == &id);
            if !loaded && !loading && self.task_history.detail_requested.as_ref() != Some(&id) {
                let requested = id.clone();
                self.task_history.detail_requested = Some(id.clone());
                self.task_history.detail_request =
                    Some((id, smol::spawn(runtime.status(requested))));
            }
        }
        dirty | self.refresh_task_picker()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use caudra_agent::background::BackgroundTasks;
    use caudra_agent::types::{TodoItem, TodoPriority, TodoStatus, ToolOutput};
    use caudra_providers::{ContentBlock, Message, Role};
    use caudra_storage::{
        background::{MAX_HISTORY_PAGE, StoredTranscript, TaskRecord, TranscriptWrite},
        sessions::{RuntimeRetry, SessionDatabase},
    };
    use futures_lite::future::yield_now;
    use serde_json::json;
    use test_case::test_case;

    use crate::app::{App, tests::test_app};

    const HISTORY_TEXT: &str = "Inspect the archived implementation.";
    const TASK_PREFIX: &str = "archived-task";
    const SUCCEEDED: &str = "succeeded";
    const TODO_CALL: &str = "archived-todos";
    const CLEAR_CALL: &str = "archived-todos-cleared";
    const TODO_TEXT: &str = "Review the archived task";

    async fn fixture() -> App {
        let mut app = test_app();
        app.state.session_mut().insert_tool_output(
            TODO_CALL.into(),
            ToolOutput::TodoList(vec![TodoItem {
                content: TODO_TEXT.into(),
                status: TodoStatus::Completed,
                priority: TodoPriority::default(),
            }]),
        );
        app.state
            .session_mut()
            .insert_tool_output(CLEAR_CALL.into(), ToolOutput::TodoList(Vec::new()));
        app.storage_writer
            .save_sync(Arc::clone(&app.state.session))
            .unwrap();
        let database = SessionDatabase::open(&app.storage).unwrap();
        for index in 0..=MAX_HISTORY_PAGE {
            let id = format!("{TASK_PREFIX}-{index}");
            let mut history = vec![Message::user(HISTORY_TEXT.into())];
            let calls = if index == 0 {
                &[TODO_CALL][..]
            } else if index == MAX_HISTORY_PAGE {
                &[TODO_CALL, CLEAR_CALL][..]
            } else {
                &[][..]
            };
            for call in calls {
                history.push(Message {
                    role: Role::Assistant,
                    content: vec![ContentBlock::tool_use(*call, "todo_write", json!({}))],
                    ..Default::default()
                });
                history.push(Message {
                    role: Role::User,
                    content: vec![ContentBlock::ToolResult {
                        tool_use_id: (*call).into(),
                        content: String::new(),
                        is_error: false,
                        output_ref: None,
                    }],
                    ..Default::default()
                });
            }
            let record = TaskRecord {
                payload: Default::default(),
                owner: Default::default(),
                created_at: 1,
                updated_at: 1,
                sequence: index as u64 + 1,
                task_id: id.clone(),
                invocation_id: id.clone(),
                root_call_id: id.clone(),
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
            };
            database
                .save_background_task_runtime(
                    app.state.session.id,
                    &record,
                    &TranscriptWrite::Save(
                        StoredTranscript::new(&json!(history).to_string()).unwrap(),
                    ),
                    &RuntimeRetry::new(None, &|| false),
                )
                .unwrap();
        }
        app.background = Some(
            BackgroundTasks::spawn(app.storage.clone(), app.state.session.id)
                .await
                .unwrap(),
        );
        app
    }

    async fn flush(app: &mut App) {
        while app.task_history_pending() {
            let _ = app.poll_task_history();
            yield_now().await;
        }
    }

    #[test_case(false; "open_and_reuse_one_cold_chat")]
    #[test_case(true; "late_preview_is_discarded")]
    fn archive_pages_and_chat_loading_are_bounded_and_selection_fenced(cancel: bool) {
        smol::block_on(async {
            let mut app = fixture().await;
            let oldest = format!("{TASK_PREFIX}-0");
            app.tasks_browse();
            flush(&mut app).await;
            assert_eq!(app.task_history.cards.len(), MAX_HISTORY_PAGE);
            assert_eq!(app.chats.len(), 1);
            assert!(
                !app.task_history_cards()
                    .iter()
                    .any(|card| card.task_id == oldest)
            );
            app.load_task_status(&oldest);
            flush(&mut app).await;
            assert_eq!(
                app.task_picker.selected_id().as_deref(),
                Some(oldest.as_str())
            );
            app.preview_task(&oldest);
            if cancel {
                app.preview_task(super::MAIN_TASK_ID);
            }
            flush(&mut app).await;
            if cancel {
                assert_eq!(app.chats.len(), 1);
                assert_eq!(app.active_chat, 0);
                return;
            }
            assert_eq!(app.chats.len(), 2);
            assert_eq!(app.chats[app.active_chat].todos()[0].content, TODO_TEXT);
            assert!(app.todo_panel.progress_tip().contains(&oldest));
            app.todo_panel.toggle();
            assert!(app.todo_panel.is_visible());
            assert_eq!(
                app.chats[app.active_chat].message_at(0).unwrap().text,
                HISTORY_TEXT
            );
            app.load_task_history(true);
            flush(&mut app).await;
            assert_eq!(app.task_history.cards.len(), 1);
            assert!(app.task_history.next.is_none());
            let latest = format!("{TASK_PREFIX}-{MAX_HISTORY_PAGE}");
            app.task_picker.select(&latest);
            app.preview_task(&latest);
            flush(&mut app).await;
            assert_eq!(app.chats.len(), 2);
            assert!(app.chats[app.active_chat].todos().is_empty());
            assert!(!app.todo_panel.is_visible());
            assert!(app.todo_panel.hint_label().is_none());
            assert_eq!(
                app.chats[app.active_chat].task_id().unwrap().as_ref(),
                latest
            );
            app.task_picker.select(&oldest);
            app.preview_task(&oldest);
            flush(&mut app).await;
            assert_eq!(app.chats.len(), 2);
            assert!(app.todo_panel.is_visible());
            assert!(app.todo_panel.progress_tip().contains(&oldest));
            app.background.as_ref().unwrap().shutdown().await.unwrap();
        });
    }
}
