use std::collections::VecDeque;
use std::mem;

use caudra_hooks::snapshot::{Availability, HookState, PauseSource};
use caudra_providers::Message;

use super::handle::HookHandle;
use super::manager::spelled;
use crate::agent::last_announced;
use crate::background_reminder::quote;
use crate::code::hooks::REARM_HINT;
use crate::prompt::HOOKS_MARKER;
use crate::{AgentEvent, EventSender, History};

pub(super) const MAX_ROWS: usize = 16;
const MAX_TEXT_BYTES: usize = 240;
const MAX_CHANGE_BYTES: usize = 768;
pub(super) const MAX_REMINDER_BYTES: usize = 16 * 1024;
const CLOSE: &str = "</system-reminder>";

#[derive(Default)]
pub(super) struct Reminder {
    changes: VecDeque<String>,
    omitted: usize,
    had_context: bool,
    pub(super) tool_request: bool,
}

impl Reminder {
    /// The session restored armed hooks, so a forced reminder restates them.
    pub(super) fn restored(&mut self) {
        self.had_context = true;
    }

    /// Notes an arming even when the model's own tool call made it, so the next request lists
    /// the hook whether or not anyone was asked.
    pub(super) fn armed(&mut self, text: String) {
        self.push(text);
    }

    /// Notes a change the model did not make through its own tool call.
    pub(super) fn note(&mut self, text: String) {
        if !self.tool_request {
            self.push(text);
        }
    }

    fn push(&mut self, mut text: String) {
        self.had_context = true;
        if self.changes.len() == MAX_ROWS {
            self.changes.pop_front();
            self.omitted = self.omitted.saturating_add(1);
        }
        text.truncate(text.floor_char_boundary(MAX_CHANGE_BYTES));
        self.changes.push_back(text);
    }

    fn render(&mut self, state: &HookState, previous: bool, force: bool) -> Option<String> {
        if self.changes.is_empty() && !(force && (self.had_context || previous)) {
            return None;
        }
        let mut text = format!("<system-reminder>\n{HOOKS_MARKER}\n\n");
        if let Some(pause) = &state.session.controls.pause {
            text.push_str(&format!(
                "Hooks are paused. {}\n",
                pause_cause(&pause.source, &pause.reason)
            ));
        }
        let armed: Vec<_> = state
            .hooks
            .iter()
            .filter(|hook| hook.armed.is_some())
            .collect();
        if armed.is_empty() {
            text.push_str("No hooks are armed.\n");
        } else {
            text.push_str("Currently armed hooks\n");
            for hook in armed.iter().take(MAX_ROWS) {
                let mut kinds: Vec<_> = hook
                    .triggers
                    .iter()
                    .map(|trigger| spelled(trigger.kind))
                    .collect();
                kinds.sort();
                kinds.dedup();
                text.push_str(&format!(
                    "- {} ({}). Triggers {}.\n",
                    quoted(&hook.name),
                    spelled(hook.kind),
                    kinds.join(", ")
                ));
            }
            if armed.len() > MAX_ROWS {
                text.push_str(&format!(
                    "{} armed hooks omitted.\n",
                    armed.len() - MAX_ROWS
                ));
            }
        }
        let stopped: Vec<_> = state
            .hooks
            .iter()
            .filter_map(|hook| match &hook.availability {
                Availability::NeedsApproval { reason } => Some((&hook.name, reason)),
                _ => None,
            })
            .collect();
        if !stopped.is_empty() {
            text.push_str("Hooks stopped until someone arms them again\n");
            for (name, reason) in stopped.iter().take(MAX_ROWS) {
                text.push_str(&format!("- {}: {reason}{REARM_HINT}.\n", quoted(name)));
            }
            if stopped.len() > MAX_ROWS {
                text.push_str(&format!(
                    "{} stopped hooks omitted.\n",
                    stopped.len() - MAX_ROWS
                ));
            }
        }
        if !self.changes.is_empty() {
            text.push_str("Changes since the previous reminder\n");
            for change in self.changes.drain(..) {
                if text.len() + change.len() + MAX_TEXT_BYTES <= MAX_REMINDER_BYTES {
                    text.push_str(&format!("- {change}\n"));
                } else {
                    self.omitted = self.omitted.saturating_add(1);
                }
            }
            let omitted = mem::take(&mut self.omitted);
            if omitted > 0 {
                text.push_str(&format!("{omitted} changes omitted.\n"));
            }
        }
        text.push_str(CLOSE);
        Some(text)
    }
}

pub(super) fn quoted(text: &str) -> String {
    quote(text, MAX_TEXT_BYTES)
}

pub(super) fn pause_cause(source: &PauseSource, reason: &str) -> String {
    let source = match source {
        PauseSource::User => "The user paused them".to_owned(),
        PauseSource::Sdk => "The SDK client paused them".to_owned(),
    };
    format!("{source} with reason {}.", quoted(reason))
}

impl HookHandle {
    pub(crate) fn refresh_reminder(
        &self,
        history: &mut History,
        event_tx: &EventSender,
        force: bool,
    ) {
        let previous = last_announced(history.as_slice(), &[HOOKS_MARKER]).is_some();
        let text = {
            let mut reminder = self.shared().reminder();
            let state = self.state();
            reminder.render(&state, previous, force)
        };
        if let Some(text) = text {
            history.push(Message::observation(text.clone()));
            let _ = event_tx.send(AgentEvent::Injected {
                text,
                message_id: history.message_ids().next_back(),
                task_event: None,
                peer_event: None,
                automation_event: None,
                autopilot_event: None,
            });
        }
    }
}
