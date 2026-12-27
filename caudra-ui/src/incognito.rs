use std::collections::VecDeque;
use std::mem;
use std::time::Instant;

use caudra_agent::AgentEvent;
use caudra_agent::cancel::{CancelToken, CancelTrigger};
use caudra_agent::incognito::{self, Control, Decision, Exchange, Host, Request, Steps, Update};
use caudra_storage::sessions::PermissionMode;
use caudra_workbench::text_field::keyboard_text;
use color_eyre::eyre::{Result, eyre};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind};
use flume::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use smol::Task;

use crate::clipboard::{ClipboardState, CopyResult};
use crate::components::escape_terminal_controls;
use crate::components::prompt_progress::{self, PromptProgress, PromptRate};
use crate::components::request_wait::RequestWaiting;
use crate::components::text_editor::{EditorKey, TextEditor};
use crate::event_loop::AGENT_SHUTDOWN_TIMEOUT;
use crate::input::InputReader;
use crate::repaint::{Cadence, IDLE_POLL};
use crate::terminal::TerminalGuard;
use crate::{color_compat, markdown, pointer, theme};

const DISCLOSURE: &str = "Closing discards this chat. Caudra records usage. Your provider receives messages and may keep them.";
const INTERRUPTED: &str = "Interrupted. This turn won't be sent with follow-ups.";
const UNAVAILABLE: &str =
    "Incognito accepts questions, /model <provider/model>, /incognito, /copy and /close.";
const THOUGHT: &str = "Thought";
const BUSY: &str = "Wait for the answer or press Esc to stop.";
const EMPTY: &str =
    "Ask about this project. Follow-ups include only completed questions and answers.";
const KEYS: &str =
    "F6 switch tabs · Ctrl+W discard · Ctrl+N new · Esc stop · Ctrl+Y copy · PgUp/PgDn scroll";
const CHUNK_BUDGET: usize = 256;
const INPUT_ROWS: u16 = 4;
const WHEEL_ROWS: u16 = 3;
const SWITCH: KeyCode = KeyCode::F(6);
pub(crate) const COMMAND: &str = "/incognito";

#[derive(Default)]
pub(crate) struct Tabs {
    tabs: Vec<PrivateTab>,
    runs: Vec<Task<()>>,
    focused: Option<usize>,
    standalone: bool,
}

struct PrivateTab {
    host: Host,
    cwd: String,
    model: Option<String>,
    input: TextEditor,
    transcript: Vec<Turn>,
    running: Option<Running>,
    notice: String,
    usage: String,
    above_bottom: u16,
    page: u16,
    clipboard: Option<ClipboardState>,
}

struct Turn {
    exchange: Exchange,
    thinking: String,
    error: Option<String>,
}

struct Running {
    exchange: Exchange,
    thinking: String,
    activity: String,
    prefill: Option<PromptProgress>,
    rate: PromptRate,
    waiting: Option<RequestWaiting>,
    /// What the last pass read off `waiting`, which moves without an update.
    waiting_line: Option<String>,
    asks: VecDeque<Ask>,
    updates: Receiver<Update>,
    decisions: Sender<Control>,
    _cancel_on_drop: CancelTrigger,
}

struct Ask {
    id: String,
    prompt: String,
    scroll: u16,
    reviewed: bool,
}

/// A run as a tab draws it: text, thinking and tool names, and how much of the prompt is read.
struct TabSteps;

impl Steps for TabSteps {
    fn steps(&mut self, event: &AgentEvent) -> Vec<Update> {
        let update = match *event {
            AgentEvent::PromptProgress {
                processed,
                total,
                cache,
            } => Some(Update::Prefill {
                processed,
                total,
                cache,
            }),
            AgentEvent::RequestWait { ref wait } => {
                Some(Update::RequestWait { wait: wait.clone() })
            }
            _ => incognito::text_only(event),
        };
        update.into_iter().collect()
    }
}

impl Tabs {
    pub(crate) fn open(&mut self, mut host: Host, cwd: String, model: Option<String>) {
        host.max_permission_mode = Some(PermissionMode::Ask);
        self.focused = Some(self.tabs.len());
        self.tabs.push(PrivateTab {
            host,
            cwd,
            model,
            input: TextEditor::new(),
            transcript: Vec::new(),
            running: None,
            notice: String::new(),
            usage: String::new(),
            above_bottom: 0,
            page: 1,
            clipboard: None,
        });
    }

    pub(crate) fn focused(&self) -> bool {
        self.focused.is_some()
    }

    pub(crate) fn stop(&mut self) -> Vec<Task<()>> {
        self.tabs.clear();
        self.focused = None;
        mem::take(&mut self.runs)
    }

    pub(crate) fn drain(&mut self) -> bool {
        let mut dirty = false;
        for (index, tab) in self.tabs.iter_mut().enumerate() {
            for _ in 0..CHUNK_BUDGET {
                let Some(run) = &tab.running else { break };
                match run.updates.try_recv() {
                    Ok(update) => tab.update(update),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => tab.interrupt(),
                }
                dirty |= self.focused == Some(index);
            }
            dirty |= tab.wait_moved(Instant::now()) && self.focused == Some(index);
        }
        dirty
    }

    pub(crate) fn input(&mut self, event: &Event) -> bool {
        if self.tabs.is_empty() {
            return false;
        }
        if let Event::Key(key) | Event::KeyWithText { key, .. } = event
            && key.code == SWITCH
            && key.modifiers.is_empty()
        {
            if key.kind == KeyEventKind::Press {
                let next = self.focused.map_or(0, |index| index + 1);
                self.focused =
                    (self.standalone || next < self.tabs.len()).then_some(next % self.tabs.len());
            }
            return true;
        }
        let Some(index) = self.focused else {
            return false;
        };
        let tab = &mut self.tabs[index];
        let action = match event {
            Event::Key(key) => tab.key(*key, None),
            Event::KeyWithText { key, text } => tab.key(*key, Some(text.as_deref())),
            Event::Paste(text) if tab.ask().is_none() => {
                tab.input.handle_text(text, true);
                Action::None
            }
            Event::Mouse(mouse) => {
                match mouse.kind {
                    MouseEventKind::ScrollUp => tab.scroll(true, WHEEL_ROWS),
                    MouseEventKind::ScrollDown => tab.scroll(false, WHEEL_ROWS),
                    _ => {}
                }
                Action::None
            }
            Event::Resize(..)
            | Event::ColorSchemeChanged(_)
            | Event::FocusGained
            | Event::FocusLost => return false,
            _ => Action::None,
        };
        match action {
            Action::None => {}
            Action::Open => {
                let host = tab.host.clone();
                let cwd = tab.cwd.clone();
                let model = tab.model.clone();
                self.open(host, cwd, model);
            }
            Action::Close => {
                self.tabs.remove(index);
                self.focused = index
                    .checked_sub(1)
                    .or_else(|| (!self.tabs.is_empty()).then_some(0));
            }
            Action::Send(request) => {
                self.runs.retain(|task| !task.is_finished());
                self.runs.push(tab.start(request));
            }
        }
        true
    }

    pub(crate) fn view(&mut self, frame: &mut Frame) {
        let Some(index) = self.focused else { return };
        pointer::begin_frame();
        let count = self.tabs.len();
        self.tabs[index].view(frame, index + 1, count);
        color_compat::downgrade_if_needed(frame.buffer_mut());
    }
}

enum Action {
    None,
    Open,
    Close,
    Send(Request),
}

impl PrivateTab {
    fn start(&mut self, request: Request) -> Task<()> {
        let (events, updates) = flume::bounded(CHUNK_BUDGET);
        let (decisions, answers) = flume::unbounded();
        let (trigger, cancel) = CancelToken::new();
        self.above_bottom = 0;
        self.running = Some(Running {
            exchange: Exchange {
                question: request.question.clone(),
                answer: String::new(),
            },
            thinking: String::new(),
            activity: "Thinking…".into(),
            prefill: None,
            rate: PromptRate::default(),
            waiting: None,
            waiting_line: None,
            asks: VecDeque::new(),
            updates,
            decisions,
            _cancel_on_drop: trigger,
        });
        smol::spawn(incognito::run(
            self.host.clone(),
            request,
            events,
            answers,
            cancel,
            Some(Box::new(TabSteps)),
        ))
    }

    fn update(&mut self, update: Update) {
        let Some(run) = &mut self.running else { return };
        match update {
            Update::Text { text } => {
                run.activity.clear();
                run.exchange.answer.push_str(&text);
            }
            Update::Thinking { text } => run.thinking.push_str(&text),
            Update::Tool { name } => run.activity = escape_terminal_controls(&name),
            Update::Prefill {
                processed,
                total,
                cache,
            } => {
                run.prefill = (processed < total).then_some(PromptProgress {
                    processed,
                    total,
                    cache,
                });
                if run.prefill.is_some() {
                    run.rate.sample(processed, Instant::now());
                } else {
                    run.rate.reset();
                }
            }
            Update::RequestWait { wait } => {
                run.waiting = wait.map(|wait| RequestWaiting::new(*wait, Instant::now()));
            }
            Update::Permission { id, tool, detail } => {
                let tool = escape_terminal_controls(&tool);
                let detail = detail
                    .split('\n')
                    .map(escape_terminal_controls)
                    .collect::<Vec<_>>()
                    .join("\n");
                let ask = Ask {
                    id,
                    prompt: format!("Allow {tool} once?\n\n{detail}"),
                    scroll: 0,
                    reviewed: false,
                };
                if let Some(old) = run.asks.iter_mut().find(|old| old.id == ask.id) {
                    *old = ask;
                } else {
                    run.asks.push_back(ask);
                }
            }
            Update::Settled { id } => run.asks.retain(|ask| ask.id != id),
            Update::Usage {
                input,
                output,
                cost,
            } => {
                self.usage = format!("{input} in · {output} out");
                if let Some(cost) = cost {
                    self.usage.push_str(&format!(" · ${cost:.4}"));
                }
            }
            Update::Done { answer, .. } => {
                run.exchange.answer = answer;
                self.finish(None);
            }
            Update::Error { message } => self.finish(Some(message)),
            Update::Session { .. } | Update::Event { .. } => {}
        }
    }

    fn wait_moved(&mut self, now: Instant) -> bool {
        let Some(run) = &mut self.running else {
            return false;
        };
        let line = run
            .waiting
            .as_ref()
            .filter(|_| run.prefill.is_none())
            .and_then(|waiting| waiting.line(now));
        let moved = line != run.waiting_line;
        run.waiting_line = line;
        moved
    }

    fn interrupt(&mut self) {
        self.finish(Some(INTERRUPTED.into()));
    }

    fn finish(&mut self, error: Option<String>) {
        if let Some(run) = self.running.take() {
            self.transcript.push(Turn {
                exchange: run.exchange,
                thinking: run.thinking,
                error,
            });
            self.notice.clear();
        }
    }

    fn ask(&mut self) -> Option<&mut Ask> {
        self.running.as_mut()?.asks.front_mut()
    }

    fn decide(&mut self, allow: bool) {
        if let Some(run) = &mut self.running
            && let Some(ask) = run.asks.front()
            && (!allow || ask.reviewed)
        {
            let id = ask.id.clone();
            run.asks.pop_front();
            if run.decisions.send(Decision { id, allow }.into()).is_err() {
                self.interrupt();
            }
        }
    }

    fn scroll(&mut self, up: bool, rows: u16) {
        let (offset, increase) = match self.ask() {
            Some(ask) => (&mut ask.scroll, !up),
            None => (&mut self.above_bottom, up),
        };
        *offset = if increase {
            offset.saturating_add(rows)
        } else {
            offset.saturating_sub(rows)
        };
    }

    fn copy(&mut self, selected: Option<&str>) {
        let text = selected
            .or_else(|| {
                self.running
                    .as_ref()
                    .map(|run| run.exchange.answer.as_str())
            })
            .or_else(|| {
                self.transcript
                    .last()
                    .map(|turn| turn.exchange.answer.as_str())
            });
        let clipboard = self.clipboard.get_or_insert_with(ClipboardState::new);
        self.notice = match clipboard.copy_text(text.unwrap_or_default()) {
            Ok(CopyResult::Copied) => "Copied",
            Ok(CopyResult::Noop) => "Nothing to copy",
            Err(_) => "Copy failed",
        }
        .into();
    }

    fn key(&mut self, key: KeyEvent, text: Option<Option<&str>>) -> Action {
        if key.kind == KeyEventKind::Release {
            return Action::None;
        }
        self.notice.clear();
        match (key.code, key.modifiers) {
            (KeyCode::Char('w'), KeyModifiers::CONTROL) if key.kind == KeyEventKind::Press => {
                return Action::Close;
            }
            (KeyCode::PageUp, _) => self.scroll(true, self.page),
            (KeyCode::PageDown, _) => self.scroll(false, self.page),
            (KeyCode::Esc, _) if self.running.is_some() => self.interrupt(),
            (KeyCode::Char('c'), KeyModifiers::CONTROL) if self.running.is_some() => {
                self.interrupt()
            }
            (KeyCode::Char('y' | 'n'), KeyModifiers::ALT) if key.kind == KeyEventKind::Press => {
                self.decide(key.code == KeyCode::Char('y'))
            }
            _ if self.ask().is_some() => {}
            (KeyCode::Char('y'), KeyModifiers::CONTROL) => self.copy(None),
            (KeyCode::Char('n'), KeyModifiers::CONTROL) if key.kind == KeyEventKind::Press => {
                return Action::Open;
            }
            (KeyCode::Enter, KeyModifiers::NONE) => return self.submit(),
            _ if let Some(generated) = keyboard_text(key, text) => {
                self.input.handle_text(generated, false)
            }
            _ => match self.input.handle_key(key) {
                EditorKey::Copy(text) => self.copy(Some(&text)),
                EditorKey::Passthrough if key.kind == KeyEventKind::Press => return Action::Close,
                _ => {}
            },
        }
        Action::None
    }

    fn submit(&mut self) -> Action {
        let draft = self.input.text();
        let question = draft.trim();
        let action = match question {
            "" => return Action::None,
            "/close" => Action::Close,
            COMMAND => Action::Open,
            "/copy" => {
                self.copy(None);
                Action::None
            }
            _ if self.running.is_some() => {
                self.notice = BUSY.into();
                return Action::None;
            }
            _ if let Some(spec) = question.strip_prefix("/model ")
                && !spec.contains(char::is_whitespace) =>
            {
                self.model = Some(spec.into());
                Action::None
            }
            _ if question.starts_with(['/', '!']) => {
                self.notice = UNAVAILABLE.into();
                return Action::None;
            }
            _ => Action::Send(Request {
                version: incognito::TEXT_ONLY_VERSION,
                cwd: self.cwd.clone(),
                model: self.model.clone(),
                question: question.into(),
                history: self
                    .transcript
                    .iter()
                    .filter(|turn| turn.error.is_none() && !turn.exchange.answer.trim().is_empty())
                    .map(|turn| turn.exchange.clone())
                    .collect(),
                items: Vec::new(),
                chat: None,
                effort: None,
                yolo: false,
                space: None,
            }),
        };
        if let Action::Send(request) = &action
            && let Err(error) = request.validate()
        {
            self.notice = error.into();
            return Action::None;
        }
        self.input.set_text(String::new());
        action
    }

    fn view(&mut self, frame: &mut Frame, index: usize, count: usize) {
        let t = theme::current();
        let area = frame.area();
        frame.render_widget(Block::default().style(t.surface_style()), area);
        let disclosure = wrapped(DISCLOSURE).style(t.status_dim);
        let rows = disclosure.line_count(area.width.max(1)) as u16;
        let [title, policy, content, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(rows),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .areas(area);
        let model = escape_terminal_controls(self.model.as_deref().unwrap_or("default chat model"));
        let cwd = escape_terminal_controls(&self.cwd);
        frame.render_widget(
            Line::styled(
                format!("Incognito {index}/{count} · read-only · {model} · {cwd}"),
                t.active,
            ),
            title,
        );
        frame.render_widget(disclosure, policy);
        if let Some(ask) = self.ask() {
            let prompt = wrapped(&ask.prompt).style(t.tool_warning);
            let last = prompt
                .line_count(content.width.max(1))
                .saturating_sub(usize::from(content.height));
            ask.scroll = ask.scroll.min(u16::try_from(last).unwrap_or(u16::MAX));
            ask.reviewed = !content.is_empty() && usize::from(ask.scroll) == last;
            let hint = if ask.reviewed {
                "Alt+Y allow once · Alt+N deny · Esc stop"
            } else {
                "PgDn review more · Alt+N deny · Esc stop"
            };
            frame.render_widget(prompt.scroll((ask.scroll, 0)), content);
            frame.render_widget(Line::styled(hint, t.accent), footer);
            self.page = content.height.max(1);
            return;
        }
        let [chat, status, input] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(INPUT_ROWS),
        ])
        .areas(content);
        self.page = chat.height.max(1);
        self.view_chat(frame, chat);
        if let Some(run) = &self.running
            && let Some(progress) = run.prefill
        {
            prompt_progress::render(frame, chat, progress, &run.rate);
        }
        let activity = if !self.notice.is_empty() {
            &self.notice
        } else if let Some(run) = &self.running {
            if let Some(waiting) = &run.waiting_line {
                waiting
            } else if run.activity.is_empty() {
                "Answering…"
            } else {
                &run.activity
            }
        } else {
            "Enter send · /model <provider/model>"
        };
        frame.render_widget(
            Line::styled(format!("{activity}  {}", self.usage), t.accent),
            status,
        );
        let block = Block::new()
            .borders(Borders::TOP)
            .border_style(t.input_border);
        let body = block.inner(input);
        frame.render_widget(block, input);
        if !body.is_empty() {
            self.input.view(frame, body);
        }
        frame.render_widget(Line::styled(KEYS, t.status_dim), footer);
    }

    fn view_chat(&mut self, frame: &mut Frame, area: Rect) {
        let t = theme::current();
        if self.transcript.is_empty() && self.running.is_none() {
            frame.render_widget(wrapped(EMPTY).style(t.status_dim), area);
            return;
        }
        let mut lines = Vec::new();
        let turns = self
            .transcript
            .iter()
            .map(|turn| (&turn.exchange, &turn.thinking, turn.error.as_deref()))
            .chain(
                self.running
                    .iter()
                    .map(|run| (&run.exchange, &run.thinking, None)),
            );
        for (exchange, thinking, error) in turns {
            lines.extend(markdown::plain_lines(
                &exchange.question,
                "You: ",
                t.user,
                t.accent,
            ));
            if !thinking.trim().is_empty() {
                lines.push(Line::styled(THOUGHT, t.thinking));
                let (thought, _) =
                    markdown::text_to_rows(thinking, t.thinking, area.width.max(1), Vec::new());
                lines.extend(thought.lines);
            }
            let (answer, _) = markdown::text_to_rows(
                &exchange.answer,
                t.assistant,
                area.width.max(1),
                Vec::new(),
            );
            lines.extend(answer.lines);
            if let Some(error) = error {
                lines.push(Line::styled(escape_terminal_controls(error), t.error));
            }
            lines.push(Line::default());
        }
        let transcript = Paragraph::new(lines).wrap(Wrap { trim: false });
        let last = transcript
            .line_count(area.width.max(1))
            .saturating_sub(usize::from(area.height));
        let last = u16::try_from(last).unwrap_or(u16::MAX);
        self.above_bottom = self.above_bottom.min(last);
        frame.render_widget(transcript.scroll((last - self.above_bottom, 0)), area);
    }
}

fn wrapped(text: &str) -> Paragraph<'_> {
    Paragraph::new(text).wrap(Wrap { trim: false })
}

pub fn run_incognito(host: Host, cwd: String, model: Option<String>) -> Result<()> {
    let (_guard, mut terminal) = TerminalGuard::init()?;
    color_compat::init();
    let input = InputReader::spawn();
    let mut tabs = Tabs {
        standalone: true,
        ..Tabs::default()
    };
    tabs.open(host, cwd, model);
    let mut dirty = true;
    while tabs.focused() {
        dirty |= tabs.drain();
        if dirty {
            terminal.draw(|frame| tabs.view(frame))?;
        }
        let timeout = if tabs.tabs.iter().any(|tab| tab.running.is_some()) {
            Cadence::SMOOTH.frame().unwrap_or(IDLE_POLL)
        } else {
            IDLE_POLL
        };
        match input.receiver().recv_timeout(timeout) {
            Ok(event) => {
                tabs.input(&event);
                dirty = true;
            }
            Err(RecvTimeoutError::Timeout) => dirty = false,
            Err(RecvTimeoutError::Disconnected) => {
                return Err(eyre!("terminal input reader stopped"));
            }
        }
    }
    crate::agent::join_all(tabs.stop(), AGENT_SHUTDOWN_TIMEOUT);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use caudra_agent::incognito::{Control, Exchange, Host, Steps, Update};
    use caudra_agent::tools::ToolRegistry;
    use caudra_agent::{AgentEvent, CancelToken};
    use caudra_storage::StateDir;
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use flume::{Receiver, Sender};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use test_case::test_case;

    use super::{Action, Running, SWITCH, TabSteps, Tabs, UNAVAILABLE};
    use crate::components::prompt_progress::{PROMPT_PROGRESS_LABEL, PromptRate};
    use crate::components::request_wait::RequestWaiting;
    use crate::components::request_wait::tests::{WAITING, wait};
    use crate::components::{buffer_text, key};

    const QUESTION: &str = "Where is the parser?";
    const ANSWER: &str = "src/parse.rs";
    const REASONING: &str = "The parser lives under src.";
    const DRAFT: &str = "an unsent follow-up";
    const PROJECT: &str = if cfg!(windows) {
        r"C:\project"
    } else {
        "/project"
    };
    const MODEL: &str = "custom/model";
    const ASK_ID: &str = "ask-1";
    const TOOL: &str = "file_read";

    fn tabs() -> Tabs {
        let host = Host::new(
            StateDir::from_path(PROJECT.into()),
            Arc::new(ToolRegistry::new()),
            Default::default(),
            Arc::default(),
        );
        let mut tabs = Tabs::default();
        tabs.open(host, PROJECT.into(), Some(MODEL.into()));
        tabs
    }

    fn begin(tabs: &mut Tabs) -> (Sender<Update>, Receiver<Control>, CancelToken) {
        let (events, updates) = flume::unbounded();
        let (decisions, answers) = flume::unbounded();
        let (trigger, token) = CancelToken::new();
        tabs.tabs[0].running = Some(Running {
            exchange: Exchange {
                question: QUESTION.into(),
                answer: String::new(),
            },
            thinking: String::new(),
            activity: String::new(),
            prefill: None,
            rate: PromptRate::default(),
            waiting: None,
            waiting_line: None,
            asks: VecDeque::new(),
            updates,
            decisions,
            _cancel_on_drop: trigger,
        });
        (events, answers, token)
    }

    fn chord(modifiers: KeyModifiers, letter: char) -> Event {
        Event::Key(KeyEvent::new(KeyCode::Char(letter), modifiers))
    }

    #[test_case(true; "standalone_has_no_spare_tab")]
    #[test_case(false; "normal_tab_is_still_available")]
    fn private_tabs_keep_streams_and_drafts_until_discarded(standalone: bool) {
        let mut tabs = tabs();
        tabs.standalone = standalone;
        let (events, _, cancel) = begin(&mut tabs);
        tabs.input(&Event::Paste(DRAFT.into()));
        tabs.input(&chord(KeyModifiers::CONTROL, 'n'));
        assert!(tabs.tabs[1].input.text().is_empty());
        events
            .send(Update::Text {
                text: ANSWER.into(),
            })
            .unwrap();
        assert!(!tabs.drain());
        tabs.input(&Event::Key(key(SWITCH)));
        assert_eq!(tabs.focused(), standalone);
        if !standalone {
            assert!(!tabs.input(&Event::Paste(QUESTION.into())));
            tabs.input(&Event::Key(key(SWITCH)));
        }
        assert_eq!(tabs.focused, Some(0));
        assert_eq!(tabs.tabs[0].input.text(), DRAFT);
        assert_eq!(
            tabs.tabs[0].running.as_ref().unwrap().exchange.answer,
            ANSWER
        );
        assert!(!cancel.is_cancelled());
        tabs.input(&chord(KeyModifiers::CONTROL, 'w'));
        assert!(cancel.is_cancelled());
        assert!(events.is_disconnected());
        tabs.input(&chord(KeyModifiers::CONTROL, 'w'));
        assert!(tabs.tabs.is_empty());
        assert!(!tabs.focused());
    }

    #[test]
    fn followups_include_only_completed_questions_and_final_answers() {
        let mut tabs = tabs();
        let (events, _, _) = begin(&mut tabs);
        events
            .send(Update::Text {
                text: "partial".into(),
            })
            .unwrap();
        events.send(Update::Tool { name: TOOL.into() }).unwrap();
        events
            .send(Update::Done {
                answer: ANSWER.into(),
                items: Vec::new(),
            })
            .unwrap();
        assert!(tabs.drain());
        let (events, _, _) = begin(&mut tabs);
        events
            .send(Update::Text {
                text: "interrupted".into(),
            })
            .unwrap();
        assert!(tabs.drain());
        tabs.input(&Event::Key(key(KeyCode::Esc)));
        let (events, _, _) = begin(&mut tabs);
        events
            .send(Update::Error {
                message: "error".into(),
            })
            .unwrap();
        assert!(tabs.drain());
        tabs.input(&Event::Paste(DRAFT.into()));
        let Action::Send(request) = tabs.tabs[0].submit() else {
            panic!("expected a follow-up")
        };
        assert_eq!(request.cwd, PROJECT);
        assert_eq!(request.model.as_deref(), Some(MODEL));
        assert_eq!(request.question, DRAFT);
        assert_eq!(request.history.len(), 1);
        assert_eq!(request.history[0].question, QUESTION);
        assert_eq!(request.history[0].answer, ANSWER);
    }

    #[test]
    fn thinking_shows_above_the_answer_and_stays_after_it_finishes() {
        let mut tabs = tabs();
        let (events, _, _) = begin(&mut tabs);
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        events
            .send(Update::Thinking {
                text: REASONING.into(),
            })
            .unwrap();
        assert!(tabs.drain());
        let frame = terminal.draw(|frame| tabs.view(frame)).unwrap();
        assert!(buffer_text(frame.buffer).contains(REASONING));
        events
            .send(Update::Done {
                answer: ANSWER.into(),
                items: Vec::new(),
            })
            .unwrap();
        assert!(tabs.drain());
        let frame = terminal.draw(|frame| tabs.view(frame)).unwrap();
        let screen = buffer_text(frame.buffer);
        let thought = screen.find(REASONING).expect("the thinking stays");
        assert!(thought < screen.find(ANSWER).expect("the answer shows"));
    }

    #[test]
    fn the_prompt_shows_how_fast_it_is_read_until_the_answer_starts() {
        const RATE_UNIT: &str = "tok/s";
        let mut tabs = tabs();
        let (events, _, _) = begin(&mut tabs);
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        let measured_from = Instant::now().checked_sub(Duration::from_secs(1)).unwrap();
        tabs.tabs[0]
            .running
            .as_mut()
            .unwrap()
            .rate
            .sample(0, measured_from);
        for (processed, total, shows) in [(1_000, 4_000, true), (0, 0, false)] {
            let progress = AgentEvent::PromptProgress {
                processed,
                total,
                cache: 0,
            };
            for update in TabSteps.steps(&progress) {
                events.send(update).unwrap();
            }
            assert!(tabs.drain());
            let frame = terminal.draw(|frame| tabs.view(frame)).unwrap();
            let screen = buffer_text(frame.buffer);
            assert_eq!(screen.contains(PROMPT_PROGRESS_LABEL), shows, "{screen}");
            assert_eq!(screen.contains(RATE_UNIT), shows, "{screen}");
        }
    }

    /// The wait moves on without an update, so it draws again by itself.
    #[test]
    fn a_question_says_what_it_waits_for_until_the_answer_starts() {
        let mut tabs = tabs();
        let (events, _, _) = begin(&mut tabs);
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        for (told, shows) in [
            (
                Some(Box::new(wait(Duration::from_millis(6_010), false))),
                true,
            ),
            (None, false),
        ] {
            for update in TabSteps.steps(&AgentEvent::RequestWait { wait: told }) {
                events.send(update).unwrap();
            }
            assert!(tabs.drain());
            let frame = terminal.draw(|frame| tabs.view(frame)).unwrap();
            let screen = buffer_text(frame.buffer);
            assert_eq!(screen.contains(WAITING), shows, "{screen}");
        }
        let sent = wait(Duration::ZERO, false);
        tabs.tabs[0].running.as_mut().unwrap().waiting =
            Some(RequestWaiting::new(sent, Instant::now()));
        assert!(!tabs.tabs[0].wait_moved(Instant::now()));
        assert!(tabs.tabs[0].wait_moved(Instant::now() + Duration::from_secs(6)));
    }

    #[test_case('y', true; "allow_once")]
    #[test_case('n', false; "deny")]
    fn permission_requires_an_explicit_decision_on_the_current_request(letter: char, allow: bool) {
        let mut tabs = tabs();
        let (events, answers, _) = begin(&mut tabs);
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        for detail in [QUESTION, ANSWER] {
            events
                .send(Update::Permission {
                    id: ASK_ID.into(),
                    tool: TOOL.into(),
                    detail: detail.into(),
                })
                .unwrap();
            assert!(tabs.drain());
            tabs.input(&chord(KeyModifiers::ALT, 'y'));
            assert!(answers.is_empty());
            let frame = terminal.draw(|frame| tabs.view(frame)).unwrap();
            let screen = buffer_text(frame.buffer);
            assert!(screen.contains(TOOL));
            assert!(screen.contains(detail));
        }
        tabs.input(&Event::Paste("yes".into()));
        tabs.input(&Event::Key(key(KeyCode::Enter)));
        assert!(answers.is_empty());
        tabs.input(&chord(KeyModifiers::ALT, letter));
        let Control::Decision(decision) = answers.try_recv().unwrap() else {
            panic!("the answer is a decision");
        };
        assert_eq!(decision.id, ASK_ID);
        assert_eq!(decision.allow, allow);
        assert!(tabs.tabs[0].ask().is_none());
        assert!(tabs.tabs[0].input.text().is_empty());
    }

    #[test_case("!pwd"; "shell")]
    #[test_case("/new"; "saved_session")]
    #[test_case("/memory"; "memory")]
    #[test_case("/hooks"; "hooks")]
    fn private_input_cannot_run_normal_actions(text: &str) {
        let mut tabs = tabs();
        tabs.input(&Event::Paste(text.into()));
        assert!(matches!(tabs.tabs[0].submit(), Action::None));
        assert_eq!(tabs.tabs[0].notice, UNAVAILABLE);
        assert_eq!(tabs.tabs[0].input.text(), text);
    }
}
