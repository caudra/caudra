//! A conversation drawn beside the session's own: a real [`Chat`] in a modal,
//! with an optional composer and a footer that says what the keys do. The
//! window never runs anything. Its owner feeds it events, starts and settles
//! runs, and acts on the [`SideAction`] a key or a click hands back.

use std::iter;
use std::mem;
use std::path::Path;
use std::time::{Duration, Instant};

use caudra_agent::agent::aside::Suggestion;
use caudra_agent::{AgentEvent, format_live_duration, format_settled_duration};
use caudra_grab::grab_scope;
use caudra_providers::{Billing, TokenUsage, format_tokens};
use caudra_storage::input_history::InputHistory;
use caudra_workbench::PointerShape;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::animation::{live_elapsed, spinner_str};
use crate::chat::{Chat, ChatEventResult};
use crate::components::input::{
    self, InputAction, InputBox, InputHit, InputState, Placeholder, Submission, control_tip,
};
use crate::components::keybindings::key;
use crate::components::modal::{ESC_LABEL, FooterHits, FooterLine, Modal};
use crate::components::request_wait::RequestWaiting;
use crate::components::status_bar::short_spend;
use crate::components::tooltip::{Tip, TipKey};
use crate::components::{DisplayMessage, DisplayRole, Overlay, counted};
use crate::input_document::{InputDraft, PasteId};
use crate::pointer;
use crate::repaint::{Cadence, Dirty};
use crate::selection::{Selection, SelectionZone, apply_highlight};
use crate::theme;

const PERCENT: u16 = 90;
/// A chat counts a positive scroll delta upwards, towards older rows.
const LINE_UP: i32 = 1;
/// The spinner and the clock, kept out of the scroll region so the wait is
/// always visible.
const STATUS_ROW: u16 = 1;
const FOOTER_ROW: u16 = 1;
/// Transcript rows a tall draft leaves standing, so the answer it follows up
/// stays in view.
const MIN_TRANSCRIPT_ROWS: u16 = 3;
/// How many lines a composer grows to in a window that never shows one.
const UNSHOWN_COMPOSER_LINES: u32 = 1;
const COPY_LABEL: &str = "y";
const CTRL_COPY_LABEL: &str = "⌃Y";
const SEND_LABEL: &str = "Enter";
const CLEAR_LABEL: &str = key::CLEAR_BTW.label;
const SCROLL_LABEL: &str = "\u{2191}\u{2193}";
const ENDS_LABEL: &str = "Home/End";
const COPY_HINT: &str = " Copy";
const CLOSE_HINT: &str = " Close";
const OBSERVE_CLOSE_HINT: &str = " back";
const SCROLL_HINT: &str = " scroll";
const ENDS_HINT: &str = " top/bottom";
const SEND_HINT: &str = " Send a follow-up";
/// While an answer is still streaming the key does not send: the thread is
/// one question deep at a time, so what it takes is held until the answer is
/// in.
const QUEUE_HINT: &str = " Queue a follow-up";
const BACK_HINT: &str = " Back to questions";
const COMPACT_BACK_HINT: &str = " Back";
const INITIAL_SEND_HINT: &str = " Send";
const COMPACT_SEND_HINT: &str = " Follow-up";
const COMPACT_QUEUE_HINT: &str = " Queue";
const CLEAR_HINT: &str = " Clear";
const STOP_HINT: &str = " Stop";
const SUMMARIZE_HINT: &str = " Summarize for chat";
const SUGGEST_HINT: &str = " Suggest an answer";
const REFINE_HINT: &str = " Refine plan";
const USE_IN_CHAT_HINT: &str = " Use in chat";
const APPLY_HINT: &str = " Apply to form";
const USE_HINT: &str = " Use";
const FOOTER_GAP: &str = "   ";
const COMPACT_FOOTER_GAP: &str = " ";
const WAITING_PLACEHOLDER: &str = "waiting for the answer…";
const QUEUED_PREFIX: &str = "queued: ";
const CLARIFICATION_PLACEHOLDER: &str = "Ask about these choices…";
const ASK_PLACEHOLDER: &str = "Ask about this conversation…";
const DRAFT_SEPARATOR: &str = "\n";
const CONTEXT_SUFFIX: &str = " context";
pub(crate) const REQUEST_NOUN: &str = "request";
const TOKENS_OUT: &str = " out";
const SUMMARY_SEPARATOR: &str = " · ";
/// Drawn under the last answer a thread kept from before the conversation it
/// reads moved on, so the reader knows the next answer sees more than it did.
pub(crate) const MOVED_ON_NOTE: &str =
    "The conversation moved on since this answer. The next question reads it as it stands now.";

const TIP_SEND: &str = "Ask the next question in this thread. While an answer is still \
streaming, the question waits until it is in";
const TIP_ASK: &str =
    "Ask about the conversation so far. Only read-only tools run, and nothing enters history";
const TIP_CLARIFY: &str = "Ask about these choices. Nothing is answered or submitted";
const TIP_COPY: &str = "Copy the selection, or the whole answer when nothing is selected";
const TIP_CLOSE: &str = "Close this window";
const TIP_KEEP: &str = "Close this side thread. It is kept until you clear it or the \
session changes, and F2 or /btw reopens it";
const TIP_BACK: &str = "Return to the question form, unchanged";
const TIP_CLEAR: &str = "Forget this side thread and start an empty one. Nothing in it is kept";
const TIP_STOP: &str = "Stop this answer. The thread and the window stay";
const TIP_SUMMARIZE: &str = "Write a message for the main chat that carries over what this \
thread settled. Nothing is sent";
const TIP_SUGGEST: &str = "Suggest answers to the form from this thread and the conversation. \
Nothing is submitted";
const TIP_REFINE: &str = "Write revisions to the plan from this thread. Nothing is sent";
const TIP_USE_IN_CHAT: &str = "Put the message in the main composer, unsent, and close this window";
const TIP_APPLY: &str = "Fill the form with the suggested answers and go back to it. Nothing \
is submitted";
const TIP_USE: &str = "Hide the plan form and put the revisions in the composer, unsent";

const CLOSE_CONTROL: Control = Control::command(ESC_LABEL, CLOSE_HINT, TIP_CLOSE, Command::Close);
/// Leads the footer while an answer streams, so a narrow one keeps it.
const STOP_CONTROL: Control = Control::command(key::QUIT.label, STOP_HINT, TIP_STOP, Command::Stop);
const SUMMARIZE_CONTROL: Control = Control::command(
    key::BTW_SUMMARIZE.label,
    SUMMARIZE_HINT,
    TIP_SUMMARIZE,
    Command::Summarize,
);
const SUGGEST_CONTROL: Control = Control::command(
    key::BTW_SUMMARIZE.label,
    SUGGEST_HINT,
    TIP_SUGGEST,
    Command::Summarize,
);
const REFINE_CONTROL: Control = Control::command(
    key::BTW_SUMMARIZE.label,
    REFINE_HINT,
    TIP_REFINE,
    Command::Summarize,
);
const USE_IN_CHAT_CONTROL: Control = Control::command(
    key::BTW_USE.label,
    USE_IN_CHAT_HINT,
    TIP_USE_IN_CHAT,
    Command::Use,
);
const APPLY_CONTROL: Control =
    Control::command(key::BTW_USE.label, APPLY_HINT, TIP_APPLY, Command::Use);
const USE_CONTROL: Control = Control::command(key::BTW_USE.label, USE_HINT, TIP_USE, Command::Use);
const CTRL_COPY_CONTROL: Control =
    Control::command(CTRL_COPY_LABEL, COPY_HINT, TIP_COPY, Command::Copy);
const OBSERVE_FOOTER: [Control; 3] = [
    Control::inert(SCROLL_LABEL, SCROLL_HINT),
    Control::inert(ENDS_LABEL, ENDS_HINT),
    Control::command(ESC_LABEL, OBSERVE_CLOSE_HINT, TIP_CLOSE, Command::Close),
];
const COPY_FOOTER: [Control; 2] = [
    Control::command(COPY_LABEL, COPY_HINT, TIP_COPY, Command::Copy),
    CLOSE_CONTROL,
];
/// Copy needs a chord here: a bare `y` is text the input is owed. Clear comes
/// last, so a narrow footer loses it before the controls a reader needs.
const FOLLOW_UP_FOOTER: [Control; 4] = [
    Control::command(SEND_LABEL, SEND_HINT, TIP_SEND, Command::Send),
    CTRL_COPY_CONTROL,
    Control::command(ESC_LABEL, CLOSE_HINT, TIP_KEEP, Command::Close),
    Control::command(CLEAR_LABEL, CLEAR_HINT, TIP_CLEAR, Command::Clear),
];
const CLARIFY_FOOTER: [Control; 3] = [
    Control::command(ESC_LABEL, BACK_HINT, TIP_BACK, Command::Close),
    Control::command(SEND_LABEL, INITIAL_SEND_HINT, TIP_CLARIFY, Command::Send),
    CTRL_COPY_CONTROL,
];
/// Before the first question there is nothing to copy or follow up.
const ASK_FOOTER: [Control; 2] = [
    Control::command(SEND_LABEL, INITIAL_SEND_HINT, TIP_ASK, Command::Send),
    CLOSE_CONTROL,
];

/// What sits under the transcript, and so what the keys do. Every footer's
/// controls answer a click as they answer their key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SideFooter {
    /// Read only: the keys scroll, Esc closes.
    Observe,
    /// `y` copies the answer; Enter, Space, or Esc closes.
    Copy,
    /// A composer takes the keys: Enter sends a follow-up, or queues it while
    /// a run is live, Esc closes and keeps the thread, the clear chord
    /// forgets it.
    FollowUp,
    /// A composer about a pending question form: Esc goes back to it.
    Clarify,
    /// A composer before the first question.
    Ask,
}

impl SideFooter {
    fn has_composer(self) -> bool {
        matches!(self, Self::FollowUp | Self::Clarify | Self::Ask)
    }

    fn stops(self) -> bool {
        matches!(self, Self::FollowUp | Self::Clarify)
    }

    fn controls(self) -> &'static [Control] {
        match self {
            Self::Observe => &OBSERVE_FOOTER,
            Self::Copy => &COPY_FOOTER,
            Self::FollowUp => &FOLLOW_UP_FOOTER,
            Self::Clarify => &CLARIFY_FOOTER,
            Self::Ask => &ASK_FOOTER,
        }
    }
}

/// Where `/btw` was opened, which says what its summary is for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum BtwOrigin {
    /// The main chat, which gets a message carrying the thread over.
    #[default]
    Chat,
    /// A question form, which gets suggested answers.
    Question,
    /// A plan waiting for approval, which gets revisions.
    Plan,
}

impl BtwOrigin {
    fn summarize_control(self) -> &'static Control {
        match self {
            Self::Chat => &SUMMARIZE_CONTROL,
            Self::Question => &SUGGEST_CONTROL,
            Self::Plan => &REFINE_CONTROL,
        }
    }
}

/// A summary the owner can use where `/btw` was opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BtwResult {
    /// A message for the main composer.
    Message(String),
    /// Revisions for the plan waiting for approval.
    Plan(String),
    /// Answers for the question form.
    Suggestion(Suggestion),
}

impl BtwResult {
    fn origin(&self) -> BtwOrigin {
        match self {
            Self::Message(_) => BtwOrigin::Chat,
            Self::Plan(_) => BtwOrigin::Plan,
            Self::Suggestion(_) => BtwOrigin::Question,
        }
    }

    fn control(&self) -> &'static Control {
        match self {
            Self::Message(_) => &USE_IN_CHAT_CONTROL,
            Self::Plan(_) => &USE_CONTROL,
            Self::Suggestion(_) => &APPLY_CONTROL,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Command {
    Copy,
    Send,
    Close,
    Clear,
    Stop,
    Summarize,
    Use,
}

/// One footer control: the key it names, the words that gloss it, what its
/// tooltip says, and what it does. An inert one only explains keys.
struct Control {
    label: &'static str,
    hint: &'static str,
    tip: &'static str,
    command: Option<Command>,
}

impl Control {
    const fn command(
        label: &'static str,
        hint: &'static str,
        tip: &'static str,
        command: Command,
    ) -> Self {
        Self {
            label,
            hint,
            tip,
            command: Some(command),
        }
    }

    const fn inert(label: &'static str, hint: &'static str) -> Self {
        Self {
            label,
            hint,
            tip: "",
            command: None,
        }
    }
}

/// What a key or the pointer asked of the window's owner.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SideAction {
    /// The pointer was outside the window.
    Ignored,
    Consumed,
    /// The window closed itself. What closing means is the owner's call.
    Close,
    /// For the clipboard: the whole answer, or what the composer cut.
    Copy(String),
    /// What a sweep over the transcript or the composer covers.
    CopySelection(String),
    /// The question the composer held, with what was attached to it.
    Submit(Submission),
    /// Open the long paste the composer folded into a chip.
    EditPaste(PasteId),
    /// Show the picture attached at this index.
    OpenImage(usize),
    /// Forget the thread the window shows.
    Clear,
    /// Stop the live run and keep the window.
    Interrupt,
    /// Ask for the summary that fits where `/btw` was opened.
    Summarize(BtwOrigin),
    /// Use the summary the last run wrote.
    Use(BtwResult),
}

/// What a run spent, request by request. Every request resends the whole
/// conversation, so their prompts are not added up: the context is the last
/// request's, which is what the status bar's gauge measures.
#[derive(Default)]
struct RunSpend {
    requests: usize,
    context: u64,
    output: u64,
    billed: Option<f64>,
    covered: Option<f64>,
}

impl RunSpend {
    fn record(&mut self, usage: TokenUsage, cost: Option<f64>, billing: Billing) {
        self.requests += 1;
        self.context = usage.context_tokens();
        self.output = self.output.saturating_add(usage.output);
        let total = match billing {
            Billing::Api => &mut self.billed,
            Billing::Subscription => &mut self.covered,
        };
        if let Some(cost) = cost {
            *total = Some(total.unwrap_or_default() + cost);
        }
    }

    /// How long the run took, then its context, requests, output and cost
    /// when any request reported them.
    fn summary(&self, settled: Duration) -> String {
        let mut parts = vec![format_settled_duration(settled)];
        if self.requests > 0 {
            parts.push(format!("{}{CONTEXT_SUFFIX}", format_tokens(self.context)));
            parts.push(counted(self.requests, REQUEST_NOUN));
            parts.push(format!("{}{TOKENS_OUT}", format_tokens(self.output)));
            parts.extend(short_spend(self.billed, self.covered));
        }
        parts.join(SUMMARY_SEPARATOR)
    }
}

pub(crate) struct SideTranscript {
    open: bool,
    title: &'static str,
    footer: SideFooter,
    /// Pinned above the transcript: the first row in the accent, the rest
    /// dimmed.
    header: Vec<String>,
    chat: Chat,
    input: InputBox,
    /// Where the composer was drawn, which is where its popups open.
    composer: Rect,
    /// A press in the composer is sweeping its text.
    composing: bool,
    spend: RunSpend,
    /// A question taken while a run was live, held until the owner can send it.
    queued: Option<Submission>,
    /// When the live run started, which is also what says one is live.
    started: Option<Instant>,
    footer_hits: FooterHits,
    popup: Rect,
    /// Where the chat was drawn, and whether a press landed in it, so only a
    /// press and release both on the chat click it.
    body: Rect,
    pressed: bool,
    /// The last sweep over the chat. It stays standing after the release
    /// until the next press, so a copy chord can still take it.
    sweep: Option<Selection>,
    sweeping: bool,
    /// What the summary control asks for.
    origin: BtwOrigin,
    /// The summary the last run wrote, until it is used or the next run starts.
    result: Option<BtwResult>,
}

impl SideTranscript {
    /// A closed window over `chat`.
    pub fn new(title: &'static str, footer: SideFooter, chat: Chat) -> Self {
        Self {
            open: false,
            title,
            footer,
            header: Vec::new(),
            chat,
            input: InputBox::new(InputHistory::default(), UNSHOWN_COMPOSER_LINES),
            composer: Rect::default(),
            composing: false,
            spend: RunSpend::default(),
            queued: None,
            started: None,
            footer_hits: FooterHits::default(),
            popup: Rect::default(),
            body: Rect::default(),
            pressed: false,
            sweep: None,
            sweeping: false,
            origin: BtwOrigin::default(),
            result: None,
        }
    }

    /// Types into `input` rather than an empty composer of its own.
    pub fn with_composer(self, input: InputBox) -> Self {
        Self { input, ..self }
    }

    pub fn open(&mut self) {
        self.open = true;
    }

    pub fn set_footer(&mut self, footer: SideFooter) {
        self.footer = footer;
        self.footer_hits.reset();
    }

    pub fn origin(&self) -> BtwOrigin {
        self.origin
    }

    /// A summary written for another origin goes with the change.
    pub fn set_origin(&mut self, origin: BtwOrigin) {
        if origin != self.origin {
            self.result = None;
        }
        self.origin = origin;
        self.footer_hits.reset();
    }

    /// Offers `result` until it is used or the next run starts, if it is for
    /// where the window was opened now.
    pub fn offer(&mut self, result: BtwResult) {
        if result.origin() == self.origin {
            self.result = Some(result);
            self.footer_hits.reset();
        }
    }

    #[cfg(test)]
    pub fn result(&self) -> Option<&BtwResult> {
        self.result.as_ref()
    }

    /// Whether the summary control asks anything now: a suggestion reads the
    /// form whether or not the thread asked about it, the others need an
    /// answer to summarize.
    fn summarizes(&self) -> bool {
        self.footer.has_composer()
            && !self.is_running()
            && (self.origin == BtwOrigin::Question || self.text().is_some())
    }

    pub fn summarize(&self) -> SideAction {
        match self.summarizes() {
            true => SideAction::Summarize(self.origin),
            false => SideAction::Consumed,
        }
    }

    fn use_result(&mut self) -> SideAction {
        self.footer_hits.reset();
        self.result
            .take()
            .map_or(SideAction::Consumed, SideAction::Use)
    }

    #[cfg(test)]
    pub fn chat(&self) -> &Chat {
        &self.chat
    }

    pub fn chat_mut(&mut self) -> &mut Chat {
        &mut self.chat
    }

    /// Feeds the chat an event of the run it shows. The events the app routes
    /// itself before a chat sees them are answered here or dropped.
    pub fn handle_event(&mut self, event: AgentEvent) -> ChatEventResult {
        match event {
            AgentEvent::StreamReset => self.chat.stream_reset(),
            event if Chat::routed_before(&event) => {}
            event => return self.chat.handle_event(event, None),
        }
        ChatEventResult::Continue
    }

    /// Pins `header` above the transcript. Dirty only when it changed.
    pub fn set_header(&mut self, header: Vec<String>) -> Dirty {
        if self.header == header {
            return Dirty::NO;
        }
        self.header = header;
        Dirty::YES
    }

    #[cfg(test)]
    pub fn header(&self) -> &[String] {
        &self.header
    }

    /// Starts the status row's clock for a run the owner just started. The
    /// footer's controls change with it, so a press held over one is let go.
    pub fn begin_run(&mut self) {
        self.started = Some(Instant::now());
        self.spend = RunSpend::default();
        self.result = None;
        self.footer_hits.reset();
    }

    /// Counts one request of the live run towards the line under its answer.
    pub fn record_request(&mut self, usage: TokenUsage, cost: Option<f64>, billing: Billing) {
        self.spend.record(usage, cost, billing);
    }

    /// Stops the clock and says under the answer what the run took and cost.
    pub fn finish_run(&mut self) {
        let Some(started) = self.started.take() else {
            return;
        };
        self.footer_hits.reset();
        self.chat.flush();
        let summary = self.spend.summary(live_elapsed(started));
        self.push_notice(summary);
    }

    pub fn is_running(&self) -> bool {
        self.started.is_some()
    }

    pub fn push_notice(&mut self, text: impl Into<String>) {
        self.chat
            .push(DisplayMessage::new(DisplayRole::Notice, text.into()));
    }

    /// The question queued behind a live run. Taken once: the owner either
    /// sends it or it is gone.
    pub fn take_queued(&mut self) -> Option<Submission> {
        self.queued.take()
    }

    /// Puts back a draft, its folded pastes and attached pictures with it.
    pub fn set_state(&mut self, state: InputState) {
        self.input.set_state(state);
    }

    #[cfg(test)]
    pub fn take_draft(&mut self) -> String {
        let draft = self.input.expanded_text();
        self.input.discard();
        draft
    }

    /// The composer, while keys type into it.
    pub fn composer(&self) -> Option<&InputBox> {
        self.text_input_active().then_some(&self.input)
    }

    pub fn composer_mut(&mut self) -> &mut InputBox {
        &mut self.input
    }

    /// Where the composer was last drawn, while it was.
    pub fn composer_area(&self) -> Option<Rect> {
        (self.text_input_active() && self.composer.width > 0).then_some(self.composer)
    }

    /// The last answer, as its source.
    pub fn text(&self) -> Option<String> {
        self.chat.last_reply_source()
    }

    /// Whether keys are typing into the composer.
    pub fn text_input_active(&self) -> bool {
        self.open && self.footer.has_composer()
    }

    pub fn contains(&self, pos: Position) -> bool {
        self.open && self.popup.contains(pos)
    }

    pub fn tick(&mut self) -> Dirty {
        match self.open {
            true => self.chat.tick(),
            false => Dirty::NO,
        }
    }

    /// A paste or typed text lands in the composer. A long paste folds into
    /// a chip, as it does in the session's own composer.
    pub fn handle_text(&mut self, text: &str, paste: bool) -> bool {
        if !self.text_input_active() {
            return false;
        }
        match paste {
            true => self.input.handle_paste(text),
            false => self.input.handle_keyboard_text(text),
        };
        true
    }

    pub fn handle_key(&mut self, key_event: KeyEvent) -> SideAction {
        let chord = key_event.modifiers.contains(KeyModifiers::CONTROL);
        if chord && key_event.code == KeyCode::Char('y') && self.footer != SideFooter::Observe {
            return self.copy();
        }
        if self.footer.has_composer() {
            return self.handle_composer_key(key_event);
        }
        if chord {
            return match key_event.code {
                KeyCode::Char('c') => self.copy_or_interrupt(),
                _ => SideAction::Consumed,
            };
        }
        match (self.footer, key_event.code) {
            (SideFooter::Observe, KeyCode::Esc | KeyCode::Char('q'))
            | (SideFooter::Copy, KeyCode::Esc | KeyCode::Enter | KeyCode::Char(' ')) => {
                self.dismiss()
            }
            (SideFooter::Copy, KeyCode::Char('y')) => self.copy(),
            (_, code) => {
                self.scroll_key(code);
                SideAction::Consumed
            }
        }
    }

    /// The composer edits as the session's own does, Up and Down recalling
    /// the questions it sent. Only the page keys move the transcript, once
    /// the draft has no overflow of its own to page, and `Ctrl+C` copies
    /// what is selected, then clears the draft, before it stops anything.
    fn handle_composer_key(&mut self, key_event: KeyEvent) -> SideAction {
        if key::CLEAR_BTW.matches(key_event) && self.footer == SideFooter::FollowUp {
            return SideAction::Clear;
        }
        if key::BTW_SUMMARIZE.matches(key_event) && self.summarizes() {
            return self.summarize();
        }
        if key::BTW_USE.matches(key_event) && self.result.is_some() {
            return self.use_result();
        }
        if key::QUIT.matches(key_event) {
            if let Some(text) = self.input.selected_text() {
                return SideAction::Copy(text);
            }
            if self.input.is_empty() || self.swept().is_some() {
                return self.copy_or_interrupt();
            }
            self.input.clear_undoably();
            return SideAction::Consumed;
        }
        let cut = key::CUT
            .matches(key_event)
            .then(|| self.input.selected_text())
            .flatten();
        match key_event.code {
            KeyCode::Esc => return self.dismiss(),
            code @ (KeyCode::PageUp | KeyCode::PageDown) => {
                if !self.input.page(code == KeyCode::PageUp) {
                    self.scroll_key(code);
                }
                return SideAction::Consumed;
            }
            _ => {}
        }
        match self.input.handle_key(key_event) {
            InputAction::Submit(submission) if submission.is_empty() => self.dismiss(),
            InputAction::Submit(submission) => self.send(submission),
            InputAction::EditPaste(id) => SideAction::EditPaste(id),
            _ => cut.map_or(SideAction::Consumed, SideAction::Copy),
        }
    }

    fn scroll_key(&mut self, code: KeyCode) {
        let chat = &mut self.chat;
        match code {
            KeyCode::Up | KeyCode::Char('k') => chat.scroll(LINE_UP),
            KeyCode::Down | KeyCode::Char('j') => chat.scroll(-LINE_UP),
            KeyCode::PageUp => chat.scroll(chat.half_page()),
            KeyCode::PageDown => chat.scroll(-chat.half_page()),
            KeyCode::Home | KeyCode::Char('g') => chat.scroll_to_top(),
            KeyCode::End | KeyCode::Char('G') => chat.enable_auto_scroll(),
            _ => {}
        }
    }

    /// The question the composer gave up. One taken while a run is live is
    /// queued instead of sent, so it cannot cancel the answer it follows up.
    fn send(&mut self, question: Submission) -> SideAction {
        if self.is_running() {
            self.queued = Some(question);
            return SideAction::Consumed;
        }
        SideAction::Submit(question)
    }

    /// The sweep if one stands, the whole answer otherwise.
    fn copy(&self) -> SideAction {
        if let Some(text) = self.swept() {
            return SideAction::CopySelection(text);
        }
        self.text().map_or(SideAction::Consumed, SideAction::Copy)
    }

    /// A standing sweep is what the gesture copies. Without one it stops a
    /// live run, and with nothing live it closes. A window that only
    /// observes has nothing of its own to stop or close this way.
    fn copy_or_interrupt(&mut self) -> SideAction {
        if let Some(text) = self.swept() {
            return SideAction::CopySelection(text);
        }
        match (self.footer, self.is_running()) {
            (SideFooter::Observe, _) => SideAction::Consumed,
            (_, true) => SideAction::Interrupt,
            (_, false) => self.dismiss(),
        }
    }

    fn dismiss(&mut self) -> SideAction {
        self.close();
        SideAction::Close
    }

    fn swept(&self) -> Option<String> {
        let sweep = self.sweep.filter(|sweep| !sweep.is_empty())?;
        let text = self.chat.extract_selection_text(&sweep, self.body);
        (!text.is_empty()).then_some(text)
    }

    /// Puts the question queued behind a live run back in the composer,
    /// ahead of whatever was typed after it, so a run that stops or a window
    /// that closes loses neither and sends nothing on its own.
    pub fn unqueue(&mut self) {
        let Some(queued) = self.queued.take() else {
            return;
        };
        let (draft, images) = self.input.take_state().into_parts();
        let typed = draft.text.trim();
        let unsent = if (typed.is_empty() && images.is_empty()) || typed == queued.text {
            InputState::new(queued.draft, queued.images)
        } else {
            let mut held = queued.images;
            held.extend(images);
            InputState::new(joined(queued.draft, draft), held)
        };
        self.input.set_state(unsent);
    }

    /// An armed scroll card under the pointer takes the wheel first, as in
    /// the main transcript, and hands back what it cannot use.
    pub fn scroll_at(&mut self, at: Position, delta: i32) {
        if self.composer.contains(at) {
            return self.input.scroll(delta);
        }
        let delta = self.chat.scroll_card_at(at.x, at.y, delta);
        if delta != 0 {
            self.chat.scroll(delta);
        }
    }

    /// The chat answers the pointer as the main transcript does: hovering
    /// marks what a click acts on, a press arms a scroll card, and a click
    /// folds or opens what it lands on. A drag over it sweeps text, copied
    /// when it is let go. A footer control acts as its key does.
    pub fn handle_mouse(&mut self, event: MouseEvent, cwd: &Path) -> SideAction {
        let at = Position::new(event.column, event.row);
        if let Some(action) = self.composer_mouse(event, at) {
            return action;
        }
        if self.sweeping {
            match event.kind {
                MouseEventKind::Drag(MouseButton::Left) => {
                    let top = self.chat.scroll_top();
                    if let Some(sweep) = &mut self.sweep {
                        sweep.update(event.row, event.column, top);
                    }
                    return SideAction::Consumed;
                }
                MouseEventKind::Up(MouseButton::Left) => {
                    self.sweeping = false;
                    if let Some(text) = self.swept() {
                        self.pressed = false;
                        self.chat.disarm_card();
                        return SideAction::CopySelection(text);
                    }
                    self.sweep = None;
                }
                _ => {}
            }
        }
        if let Some(index) = self.footer_hits.handle_mouse(event) {
            return self.press(index);
        }
        if self.chat.handle_card_scrollbar(&event) || self.chat.handle_scrollbar(&event) {
            return SideAction::Consumed;
        }
        let body = self.body;
        let on_body = body.contains(at);
        let pressed = mem::replace(
            &mut self.pressed,
            on_body && event.kind == MouseEventKind::Down(MouseButton::Left),
        );
        let chat = &mut self.chat;
        match event.kind {
            MouseEventKind::Moved if on_body => {
                chat.update_hover(event.row, event.column, body, false, cwd);
            }
            MouseEventKind::Moved => {
                chat.clear_hover();
                chat.disarm_card();
            }
            MouseEventKind::Down(MouseButton::Left) if on_body => {
                chat.arm_card_at(event.column, event.row);
                self.sweep = Some(Selection::start(
                    event.row,
                    event.column,
                    body,
                    SelectionZone::Messages,
                    chat.scroll_top(),
                ));
                self.sweeping = true;
                self.input.clear_selection();
                self.input.clear_hover();
            }
            MouseEventKind::Down(_) => self.sweep = None,
            MouseEventKind::Up(MouseButton::Left)
                if pressed && on_body && !chat.armed_card_at(event.column, event.row) =>
            {
                if !chat.toggle_decisions_at(event.column, event.row, body) {
                    chat.handle_click(event.row, body);
                }
            }
            MouseEventKind::ScrollUp => chat.scroll(LINE_UP),
            MouseEventKind::ScrollDown => chat.scroll(-LINE_UP),
            _ => {}
        }
        match self.popup.contains(at) {
            true => SideAction::Consumed,
            false => SideAction::Ignored,
        }
    }

    /// The composer answers the pointer as the session's own does: a press
    /// places the caret or opens the chip under it, a drag selects, and the
    /// release copies what it selected. `None` when the event is not the
    /// composer's.
    fn composer_mouse(&mut self, event: MouseEvent, at: Position) -> Option<SideAction> {
        let area = input::content_area(self.composer);
        let (row, column) = (event.row, event.column);
        if self.composing {
            match event.kind {
                MouseEventKind::Drag(MouseButton::Left) => {
                    self.input.handle_drag(area, row, column, true);
                    return Some(SideAction::Consumed);
                }
                MouseEventKind::Up(MouseButton::Left) => {
                    self.composing = false;
                    return Some(
                        self.input
                            .selected_text()
                            .map_or(SideAction::Consumed, SideAction::CopySelection),
                    );
                }
                _ => {}
            }
        }
        if self.composer.width == 0 {
            return None;
        }
        if self.input.handle_scrollbar(&event) {
            return Some(SideAction::Consumed);
        }
        if !self.composer.contains(at) {
            if event.kind == MouseEventKind::Moved {
                self.input.clear_hover();
            }
            return None;
        }
        match event.kind {
            MouseEventKind::Moved => {
                self.input.update_hover(area, row, column, true);
                self.chat.clear_hover();
                Some(SideAction::Consumed)
            }
            MouseEventKind::Down(MouseButton::Left) => {
                self.sweep = None;
                Some(match self.input.handle_click(area, row, column, true) {
                    Some(InputHit::Paste(id)) => SideAction::EditPaste(id),
                    Some(InputHit::Image(index)) => SideAction::OpenImage(index),
                    Some(InputHit::Mention { .. }) | None => {
                        self.composing = true;
                        SideAction::Consumed
                    }
                })
            }
            _ => None,
        }
    }

    /// The controls the footer draws, in the order a narrow one keeps them:
    /// a summary ready to use leads, and the control that asks for one comes
    /// last.
    fn controls(&self) -> impl Iterator<Item = &'static Control> + Clone {
        let stop = (self.footer.stops() && self.is_running()).then_some(&STOP_CONTROL);
        let used = self.result.as_ref().map(BtwResult::control);
        let summarize = self.summarizes().then(|| self.origin.summarize_control());
        stop.into_iter()
            .chain(used)
            .chain(self.footer.controls())
            .chain(summarize)
    }

    /// The pressable control at `index` among the ones the footer drew.
    fn pressable(&self, index: usize) -> Option<(&'static Control, Command)> {
        self.controls()
            .filter_map(|control| control.command.map(|command| (control, command)))
            .nth(index)
    }

    fn press(&mut self, index: usize) -> SideAction {
        match self.pressable(index).map(|(_, command)| command) {
            Some(Command::Copy) => self.copy(),
            Some(Command::Send) => match self.input.take_submission() {
                Some(question) => self.send(question),
                None => SideAction::Consumed,
            },
            Some(Command::Close) => self.dismiss(),
            Some(Command::Clear) => SideAction::Clear,
            Some(Command::Stop) if self.is_running() => SideAction::Interrupt,
            Some(Command::Summarize) => self.summarize(),
            Some(Command::Use) => self.use_result(),
            Some(Command::Stop) | None => SideAction::Consumed,
        }
    }

    /// Each control is one phrase, key and gloss together, so the pointer
    /// marks and presses the whole of what it reads. A footer too wide for
    /// its row says less about each control and then drops the last ones, so
    /// the controls that stay are drawn whole.
    fn footer_line(&self, width: u16) -> FooterLine {
        let theme = theme::current();
        let controls = self.controls();
        let roomy: usize = controls
            .clone()
            .enumerate()
            .map(|(index, control)| {
                control.label.width()
                    + self.control_hint(control, false, width).width()
                    + usize::from(index > 0) * FOOTER_GAP.width()
            })
            .sum();
        let compact = self.footer == SideFooter::Clarify || roomy > usize::from(width);
        let gap = match compact {
            true => COMPACT_FOOTER_GAP,
            false => FOOTER_GAP,
        };
        let mut footer = FooterLine::default();
        let mut used = 0;
        for (index, control) in controls.enumerate() {
            let hint = self.control_hint(control, compact, width);
            used += control.label.width() + hint.width() + usize::from(index > 0) * gap.width();
            if compact && used > usize::from(width) {
                break;
            }
            if index > 0 {
                footer.text(gap, theme.tool_dim);
            }
            match control.command {
                Some(_) => {
                    footer.command(control.label, theme.keybind_key);
                    footer.describe(hint, theme.tool_dim);
                }
                None => {
                    footer.text(control.label, theme.keybind_key);
                    footer.text(hint, theme.tool_dim);
                }
            }
        }
        footer
    }

    fn control_hint(&self, control: &Control, compact: bool, width: u16) -> &'static str {
        match control.command {
            Some(Command::Close)
                if self.footer == SideFooter::Clarify
                    && control.label.width() + BACK_HINT.width() > usize::from(width) =>
            {
                COMPACT_BACK_HINT
            }
            Some(Command::Send) if compact && self.is_running() => COMPACT_QUEUE_HINT,
            Some(Command::Send) if compact && self.footer == SideFooter::FollowUp => {
                COMPACT_SEND_HINT
            }
            Some(Command::Send) if self.is_running() => QUEUE_HINT,
            _ => control.hint,
        }
    }

    /// An empty composer says why it is empty: what is already queued, that
    /// the run has to finish first, or what it is for.
    fn placeholder(&self) -> Option<String> {
        if let Some(question) = &self.queued {
            let question = question.text.replace('\n', " ");
            return Some(format!("{QUEUED_PREFIX}{question}"));
        }
        if self.is_running() {
            return Some(WAITING_PLACEHOLDER.to_owned());
        }
        match self.footer {
            SideFooter::Clarify => Some(CLARIFICATION_PLACEHOLDER.to_owned()),
            SideFooter::Ask => Some(ASK_PLACEHOLDER.to_owned()),
            SideFooter::Observe | SideFooter::Copy | SideFooter::FollowUp => None,
        }
    }

    /// The composer grows with its draft until the transcript is down to
    /// [`MIN_TRANSCRIPT_ROWS`].
    fn composer_rows(&self, width: u16, room: u16) -> u16 {
        match self.footer.has_composer() {
            true => self
                .input
                .height(width)
                .min(room.saturating_sub(MIN_TRANSCRIPT_ROWS)),
            false => 0,
        }
    }

    fn draw_header(&self, frame: &mut Frame, area: Rect) {
        let theme = theme::current();
        let lines: Vec<Line> = self
            .header
            .iter()
            .enumerate()
            .map(|(row, text)| {
                let style = match row {
                    0 => theme.accent,
                    _ => theme.tool_dim,
                };
                Line::from(Span::styled(text.clone(), style))
            })
            .collect();
        frame.render_widget(Paragraph::new(lines), area);
    }

    fn draw_status(
        frame: &mut Frame,
        area: Rect,
        started: Instant,
        waiting: Option<&RequestWaiting>,
    ) {
        let theme = theme::current();
        let elapsed = live_elapsed(started);
        let words = waiting
            .and_then(|waiting| waiting.line(Instant::now()))
            .unwrap_or_else(|| format_live_duration(elapsed));
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(spinner_str(elapsed.as_millis()), theme.spinner),
                Span::styled(format!(" {words}"), theme.tool_dim),
            ])),
            area,
        );
    }

    /// The chrome is claimed from the bottom up, so a short window loses
    /// transcript rows rather than the rows that say what is happening.
    /// `ghost` is the rest of the command the palette suggests.
    pub fn view(&mut self, frame: &mut Frame, area: Rect, ghost: Option<&str>) -> Rect {
        if !self.open {
            return Rect::default();
        }
        grab_scope!("side_transcript", area);
        let modal = Modal {
            title: self.title,
            width_percent: PERCENT,
            max_height_percent: PERCENT,
        };
        let (popup, inner) = modal.render(frame, area, area.height);
        let header_rows = u16::try_from(self.header.len())
            .unwrap_or(u16::MAX)
            .min(inner.height);
        let fixed_rows = u16::from(self.is_running()) * STATUS_ROW + FOOTER_ROW;
        let room = inner.height.saturating_sub(header_rows + fixed_rows);
        let composer_rows = self.composer_rows(inner.width, room);
        let body = Rect {
            y: inner.y + header_rows,
            height: room.saturating_sub(composer_rows),
            ..inner
        };
        let mut row = body.bottom();
        let mut claim = |height: u16| {
            let taken = Rect {
                y: row,
                height: height.min(inner.bottom().saturating_sub(row)),
                ..inner
            };
            row = taken.bottom();
            taken
        };
        let status = self.started.map(|started| (claim(STATUS_ROW), started));
        let input = self.footer.has_composer().then(|| claim(composer_rows));
        let footer_row = claim(FOOTER_ROW);

        self.draw_header(
            frame,
            Rect {
                height: header_rows,
                ..inner
            },
        );
        pointer::mark_all(
            iter::once(body).chain(input.map(input::content_area)),
            PointerShape::Text,
        );
        if self.chat.message_count() > 0 {
            self.chat.view(frame, body, self.sweeping, false);
        }
        if let Some(sweep) = self.sweep
            && let Some(screen) = sweep.to_screen(self.chat.scroll_top())
        {
            apply_highlight(frame.buffer_mut(), sweep.highlight_area(), &screen);
        }
        if let Some((status, started)) = status {
            let waiting = self.chat.request_wait();
            Self::draw_status(frame, status, started, waiting);
        }
        if let Some(input) = input {
            let placeholder = self.placeholder();
            let hint = placeholder
                .as_deref()
                .map_or(Placeholder::Blank, Placeholder::Hint);
            let rail = theme::current().accent;
            self.input.view(frame, input, hint, rail, true, None, ghost);
        }
        self.composer = input.unwrap_or_default();
        let footer = self.footer_line(footer_row.width);
        self.footer_hits.set(footer.hits(footer_row, 0, 1));
        frame.render_widget(
            Paragraph::new(footer.line(self.footer_hits.hovered())),
            footer_row,
        );
        self.body = body;
        self.popup = popup;
        popup
    }

    #[cfg(test)]
    pub(crate) fn input_text(&self) -> String {
        self.input.expanded_text()
    }

    #[cfg(test)]
    pub(crate) fn footer_hit(&self, index: usize) -> Rect {
        self.footer_hits.hit(index)
    }
}

impl Overlay for SideTranscript {
    fn is_open(&self) -> bool {
        self.open
    }

    /// Hides the window and keeps what it shows: the chat, and what was left
    /// unsent as the composer's draft.
    fn close(&mut self) {
        self.unqueue();
        self.open = false;
        self.chat.clear_hover();
        self.chat.disarm_card();
        self.footer_hits.reset();
        self.popup = Rect::default();
        self.body = Rect::default();
        self.composer = Rect::default();
        self.composing = false;
        self.input.clear_hover();
        self.pressed = false;
        self.sweep = None;
        self.sweeping = false;
    }

    fn cadence(&self) -> Cadence {
        Cadence::when(
            self.open,
            Cadence::any([
                self.chat.cadence(),
                Cadence::when(self.is_running(), Cadence::SPINNER),
            ]),
        )
    }

    fn tooltip(&self) -> Option<Tip> {
        self.footer_hits
            .tip(TipKey::FooterHint, |index| {
                let (control, _) = self.pressable(index)?;
                Some(control_tip(control.tip, control.label))
            })
            .or_else(|| self.input.hover_tip())
            .or_else(|| self.chat.hover_tip())
    }
}

/// `draft` after `head`, on a line of its own, each keeping its folded pastes.
fn joined(head: InputDraft, draft: InputDraft) -> InputDraft {
    let offset = head.text.len() + DRAFT_SEPARATOR.len();
    let paste_ranges = head
        .paste_ranges
        .into_iter()
        .chain(
            draft
                .paste_ranges
                .into_iter()
                .map(|range| range.start + offset..range.end + offset),
        )
        .collect();
    InputDraft {
        text: format!("{}{DRAFT_SEPARATOR}{}", head.text, draft.text),
        paste_ranges,
    }
}

#[cfg(test)]
mod tests {
    use caudra_config::UiConfig;
    use caudra_lua::EventHandle;
    use caudra_providers::NOT_BILLED_MARK;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use test_case::test_case;

    use super::*;
    use crate::components::{buffer_text, key};

    const TITLE: &str = " Side thread ";
    const CHAT_NAME: &str = "side";
    const ANSWER: &str = "The cache key is the session id.";
    const QUESTION: &str = "why";
    const LATER: &str = "and then";
    const SWEPT_CHARS: usize = 9;
    const WIDE: u16 = 100;
    const ROOMY: u16 = 180;
    const NARROW: u16 = 40;
    const TINY: u16 = 20;
    const HEIGHT: u16 = 24;
    const FILLER_ROWS: usize = 60;
    const INPUT_TOKENS: u64 = 1_200;
    const PROMPT_TOKENS: u64 = 143_500;
    const OUTPUT_TOKENS: u64 = 340;
    const REQUEST_COST: f64 = 0.02;
    const HEADER_TOP: &str = "Side conversation";
    const HEADER_FORK: &str = "Forked from main";
    const NOT_DRAWN: &str = "the window must draw what it was given";
    const STILL_FOLLOWING: &str = "a scroll key must move the transcript off the bottom";
    const ANSWER_ROW_MISSING: &str = "the answer must be drawn to sweep it";
    const PASTED: &str = "one\ntwo\nthree";
    const PASTE_CHIP: &str = "[Pasted 3 lines]";
    const COMPOSER_LINES: u32 = 8;
    const TALL_DRAFT_LINES: usize = 40;
    const NOT_SENT_WHOLE: &str = "Enter must send the whole draft";

    fn window(footer: SideFooter) -> SideTranscript {
        let chat = Chat::new(
            CHAT_NAME.to_owned(),
            Path::new("."),
            UiConfig::default(),
            EventHandle::disconnected_for_test(),
        );
        let composer = InputBox::new(InputHistory::default(), COMPOSER_LINES);
        let mut side = SideTranscript::new(TITLE, footer, chat).with_composer(composer);
        side.open();
        side
    }

    fn answered(footer: SideFooter) -> SideTranscript {
        let mut side = window(footer);
        side.chat_mut().push(DisplayMessage::new(
            DisplayRole::Assistant,
            ANSWER.to_owned(),
        ));
        side
    }

    fn draw(side: &mut SideTranscript, width: u16) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(width, HEIGHT)).expect("terminal");
        terminal
            .draw(|frame| {
                side.view(frame, frame.area(), None);
            })
            .expect("draw");
        terminal.backend().buffer().clone()
    }

    fn type_text(side: &mut SideTranscript, text: &str) {
        for c in text.chars() {
            side.handle_key(key(KeyCode::Char(c)));
        }
    }

    fn submitted(action: SideAction) -> Option<String> {
        match action {
            SideAction::Submit(submission) => Some(submission.text),
            _ => None,
        }
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn mouse(side: &mut SideTranscript, kind: MouseEventKind, at: Position) -> SideAction {
        let event = MouseEvent {
            kind,
            column: at.x,
            row: at.y,
            modifiers: KeyModifiers::NONE,
        };
        side.handle_mouse(event, Path::new("."))
    }

    fn find(buffer: &Buffer, text: &str) -> Option<Position> {
        let wanted: Vec<String> = text.chars().map(String::from).collect();
        let area = buffer.area;
        (area.top()..area.bottom()).find_map(|y| {
            let cells: Vec<&str> = (area.left()..area.right())
                .map(|x| buffer[(x, y)].symbol())
                .collect();
            cells
                .windows(wanted.len())
                .position(|window| window == wanted.as_slice())
                .map(|x| Position::new(x as u16, y))
        })
    }

    #[test_case(SideFooter::Observe, "Esc back" ; "observe")]
    #[test_case(SideFooter::Copy, "y Copy" ; "copy")]
    #[test_case(SideFooter::FollowUp, "Enter Send a follow-up" ; "follow_up")]
    #[test_case(SideFooter::Clarify, "Esc Back to questions" ; "clarify")]
    #[test_case(SideFooter::Ask, "Enter Send" ; "ask")]
    fn renders_title_chat_and_footer(footer: SideFooter, control: &str) {
        let mut side = answered(footer);
        let screen = buffer_text(&draw(&mut side, WIDE));
        for drawn in [TITLE.trim(), ANSWER, control] {
            assert!(screen.contains(drawn), "{NOT_DRAWN}: {drawn}");
        }
    }

    #[test_case(SideFooter::FollowUp, NARROW, "Enter Follow-up", "Clear" ; "follow_up_drops_clear")]
    #[test_case(SideFooter::Observe, NARROW, "Esc back", "   Esc" ; "observe_closes_its_gaps")]
    #[test_case(SideFooter::Clarify, NARROW, "Esc Back to questions Enter Send", "Copy" ; "clarify_drops_copy")]
    #[test_case(SideFooter::Clarify, TINY, "Esc Back", "questions" ; "clarify_says_back")]
    fn narrow_footers_say_less(footer: SideFooter, width: u16, shown: &str, dropped: &str) {
        let mut side = answered(footer);
        let screen = buffer_text(&draw(&mut side, width));
        assert!(screen.contains(shown), "{NOT_DRAWN}: {shown}");
        assert!(!screen.contains(dropped), "{dropped} must give way");
    }

    #[test_case(false, " Send a follow-up" ; "idle_sends")]
    #[test_case(true, " Queue a follow-up" ; "running_queues")]
    fn the_send_control_says_what_it_does(running: bool, hint: &str) {
        let mut side = answered(SideFooter::FollowUp);
        if running {
            side.begin_run();
        }
        let screen = buffer_text(&draw(&mut side, WIDE));
        assert!(screen.contains(hint), "{NOT_DRAWN}: {hint}");
    }

    #[test_case(SideFooter::FollowUp, true, true ; "follow_up_running")]
    #[test_case(SideFooter::FollowUp, false, false ; "follow_up_idle")]
    #[test_case(SideFooter::Clarify, true, true ; "clarify_running")]
    #[test_case(SideFooter::Copy, true, false ; "copy_keeps_its_own_keys")]
    fn stop_shows_while_an_answer_streams(footer: SideFooter, running: bool, shown: bool) {
        let mut side = answered(footer);
        if running {
            side.begin_run();
        }
        let screen = buffer_text(&draw(&mut side, WIDE));
        assert_eq!(screen.contains(STOP_HINT.trim()), shown, "{screen}");
    }

    #[test_case(WIDE ; "wide")]
    #[test_case(NARROW ; "narrow")]
    fn the_stop_control_interrupts_and_a_narrow_footer_keeps_it(width: u16) {
        let mut side = answered(SideFooter::FollowUp);
        side.begin_run();
        let screen = buffer_text(&draw(&mut side, width));
        assert!(screen.contains(STOP_HINT.trim()), "{NOT_DRAWN}: {screen}");
        let stop = side.footer_hit(0).as_position();
        mouse(&mut side, MouseEventKind::Down(MouseButton::Left), stop);
        assert_eq!(
            mouse(&mut side, MouseEventKind::Up(MouseButton::Left), stop),
            SideAction::Interrupt
        );
        assert!(side.is_open());
    }

    #[test]
    fn a_press_on_stop_never_lands_on_what_replaces_it() {
        let mut side = answered(SideFooter::FollowUp);
        type_text(&mut side, LATER);
        side.begin_run();
        draw(&mut side, WIDE);
        let stop = side.footer_hit(0).as_position();
        mouse(&mut side, MouseEventKind::Down(MouseButton::Left), stop);

        side.finish_run();
        draw(&mut side, WIDE);

        assert_eq!(
            mouse(&mut side, MouseEventKind::Up(MouseButton::Left), stop),
            SideAction::Consumed
        );
        assert_eq!(side.input_text(), LATER);
    }

    #[test_case(BtwOrigin::Chat, SUMMARIZE_HINT ; "chat_summarizes")]
    #[test_case(BtwOrigin::Question, SUGGEST_HINT ; "question_suggests")]
    #[test_case(BtwOrigin::Plan, REFINE_HINT ; "plan_refines")]
    fn the_summary_control_fits_where_btw_opened(origin: BtwOrigin, hint: &str) {
        let mut side = answered(SideFooter::FollowUp);
        side.set_origin(origin);
        let screen = buffer_text(&draw(&mut side, ROOMY));
        assert!(screen.contains(hint.trim()), "{NOT_DRAWN}: {screen}");
        assert_eq!(
            side.handle_key(key::BTW_SUMMARIZE.to_key_event()),
            SideAction::Summarize(origin)
        );
    }

    #[test_case(BtwOrigin::Chat, false, false ; "chat_needs_an_answer")]
    #[test_case(BtwOrigin::Question, false, true ; "question_reads_the_form")]
    #[test_case(BtwOrigin::Question, true, false ; "not_while_running")]
    fn the_summary_control_waits_for_something_to_summarize(
        origin: BtwOrigin,
        running: bool,
        offered: bool,
    ) {
        let mut side = window(SideFooter::FollowUp);
        side.set_origin(origin);
        if running {
            side.begin_run();
        }
        let screen = buffer_text(&draw(&mut side, ROOMY));
        assert_eq!(
            screen.contains(origin.summarize_control().hint.trim()),
            offered,
            "{screen}"
        );
        assert_eq!(side.summarize() == SideAction::Summarize(origin), offered);
    }

    #[test_case(BtwResult::Message(ANSWER.into()), USE_IN_CHAT_HINT ; "message")]
    #[test_case(BtwResult::Plan(ANSWER.into()), USE_HINT ; "plan")]
    #[test_case(BtwResult::Suggestion(Suggestion { answers: Vec::new() }), APPLY_HINT ; "suggestion")]
    fn an_offered_summary_is_used_once(result: BtwResult, hint: &str) {
        let mut side = answered(SideFooter::FollowUp);
        side.set_origin(result.origin());
        side.offer(result.clone());
        let screen = buffer_text(&draw(&mut side, NARROW));
        assert!(screen.contains(hint.trim()), "{NOT_DRAWN}: {screen}");
        let used = side.footer_hit(0).as_position();
        mouse(&mut side, MouseEventKind::Down(MouseButton::Left), used);
        assert_eq!(
            mouse(&mut side, MouseEventKind::Up(MouseButton::Left), used),
            SideAction::Use(result)
        );
        assert_eq!(side.result(), None);
        assert!(!matches!(
            side.handle_key(key::BTW_USE.to_key_event()),
            SideAction::Use(_)
        ));
    }

    #[test]
    fn a_summary_for_another_origin_is_not_offered() {
        let mut side = answered(SideFooter::FollowUp);
        side.set_origin(BtwOrigin::Plan);
        side.offer(BtwResult::Message(ANSWER.into()));
        assert_eq!(side.result(), None);
    }

    #[test]
    fn changing_origin_withdraws_an_offered_summary() {
        let mut side = answered(SideFooter::FollowUp);
        side.offer(BtwResult::Message(ANSWER.into()));
        side.set_origin(BtwOrigin::Plan);
        assert_eq!(side.result(), None);
    }

    #[test]
    fn the_next_run_withdraws_an_offered_summary() {
        let mut side = answered(SideFooter::FollowUp);
        side.offer(BtwResult::Message(ANSWER.into()));
        side.begin_run();
        assert_eq!(side.result(), None);
    }

    #[test_case(SideFooter::Observe, KeyCode::Char('k') ; "observe_k")]
    #[test_case(SideFooter::Observe, KeyCode::Home ; "observe_home")]
    #[test_case(SideFooter::Copy, KeyCode::PageUp ; "copy_page_up")]
    #[test_case(SideFooter::FollowUp, KeyCode::PageUp ; "follow_up_page_up")]
    fn scroll_keys_leave_the_bottom(footer: SideFooter, code: KeyCode) {
        let mut side = window(footer);
        for row in 0..FILLER_ROWS {
            side.chat_mut()
                .push(DisplayMessage::new(DisplayRole::Assistant, row.to_string()));
        }
        draw(&mut side, WIDE);
        assert_eq!(side.handle_key(key(code)), SideAction::Consumed);
        assert!(!side.chat().auto_scroll(), "{STILL_FOLLOWING}");
        side.handle_key(key(KeyCode::End));
        assert_eq!(
            side.chat().auto_scroll(),
            !footer.has_composer(),
            "End follows again only where it is not the composer's"
        );
    }

    #[test_case(SideFooter::Observe, KeyCode::Esc ; "observe_esc")]
    #[test_case(SideFooter::Observe, KeyCode::Char('q') ; "observe_q")]
    #[test_case(SideFooter::Copy, KeyCode::Enter ; "copy_enter")]
    #[test_case(SideFooter::Copy, KeyCode::Char(' ') ; "copy_space")]
    #[test_case(SideFooter::FollowUp, KeyCode::Esc ; "follow_up_esc")]
    #[test_case(SideFooter::FollowUp, KeyCode::Enter ; "follow_up_empty_enter")]
    #[test_case(SideFooter::Clarify, KeyCode::Esc ; "clarify_esc")]
    #[test_case(SideFooter::Ask, KeyCode::Esc ; "ask_esc")]
    fn close_keys_close(footer: SideFooter, code: KeyCode) {
        let mut side = answered(footer);
        assert_eq!(side.handle_key(key(code)), SideAction::Close);
        assert!(!side.is_open());
        assert_eq!(side.chat().last_reply_source().as_deref(), Some(ANSWER));
    }

    #[test]
    fn observe_ignores_typing() {
        let mut side = answered(SideFooter::Observe);
        for key_event in [key(KeyCode::Char('x')), key(KeyCode::Enter), ctrl('c')] {
            assert_eq!(side.handle_key(key_event), SideAction::Consumed);
        }
        assert!(!side.handle_text(QUESTION, true));
        assert!(side.is_open());
        assert!(side.input_text().is_empty());
    }

    #[test_case(SideFooter::FollowUp ; "follow_up")]
    #[test_case(SideFooter::Clarify ; "clarify")]
    #[test_case(SideFooter::Ask ; "ask")]
    fn the_composer_submits_what_was_typed(footer: SideFooter) {
        let mut side = window(footer);
        type_text(&mut side, QUESTION);
        assert_eq!(
            submitted(side.handle_key(key(KeyCode::Enter))).as_deref(),
            Some(QUESTION)
        );
        assert!(side.input_text().is_empty());
        assert!(side.is_open());
    }

    #[test]
    fn a_restored_draft_is_what_enter_sends() {
        let mut side = window(SideFooter::Ask);
        let draft = InputDraft {
            text: QUESTION.to_owned(),
            ..InputDraft::default()
        };
        side.set_state(InputState::new(draft, Vec::new()));
        assert_eq!(
            submitted(side.handle_key(key(KeyCode::Enter))).as_deref(),
            Some(QUESTION)
        );
    }

    #[test]
    fn the_first_answer_turns_ask_into_a_follow_up() {
        let mut side = answered(SideFooter::Ask);
        side.set_footer(SideFooter::FollowUp);
        let screen = buffer_text(&draw(&mut side, WIDE));
        assert!(
            screen.contains(SEND_HINT.trim()),
            "{NOT_DRAWN}: {SEND_HINT}"
        );
        assert_eq!(
            side.handle_key(key::CLEAR_BTW.to_key_event()),
            SideAction::Clear
        );
    }

    #[test]
    fn a_question_during_a_run_is_queued() {
        let mut side = window(SideFooter::FollowUp);
        side.begin_run();
        type_text(&mut side, QUESTION);
        assert_eq!(side.handle_key(key(KeyCode::Enter)), SideAction::Consumed);
        let screen = buffer_text(&draw(&mut side, WIDE));
        assert!(screen.contains(&format!("{QUEUED_PREFIX}{QUESTION}")));
        assert_eq!(
            side.take_queued().map(|queued| queued.text).as_deref(),
            Some(QUESTION)
        );
    }

    #[test]
    fn closing_keeps_what_was_left_unsent() {
        let mut side = window(SideFooter::FollowUp);
        side.begin_run();
        type_text(&mut side, QUESTION);
        side.handle_key(key(KeyCode::Enter));
        type_text(&mut side, LATER);
        assert_eq!(side.handle_key(key(KeyCode::Esc)), SideAction::Close);
        assert_eq!(
            side.take_draft(),
            format!("{QUESTION}{DRAFT_SEPARATOR}{LATER}")
        );
        assert!(side.take_queued().is_none());
    }

    #[test_case(SideFooter::FollowUp, true, SideAction::Interrupt ; "follow_up_running_interrupts")]
    #[test_case(SideFooter::FollowUp, false, SideAction::Close ; "follow_up_idle_closes")]
    #[test_case(SideFooter::Copy, true, SideAction::Interrupt ; "copy_running_interrupts")]
    #[test_case(SideFooter::Observe, true, SideAction::Consumed ; "observe_never_stops_anything")]
    fn ctrl_c_copies_or_interrupts(footer: SideFooter, running: bool, expected: SideAction) {
        let mut side = window(footer);
        if running {
            side.begin_run();
        }
        assert_eq!(side.handle_key(ctrl('c')), expected);
    }

    #[test_case(false, SideAction::Close ; "idle_then_closes")]
    #[test_case(true, SideAction::Interrupt ; "running_then_interrupts")]
    fn ctrl_c_clears_a_draft_undoably_first(running: bool, then: SideAction) {
        let mut side = window(SideFooter::FollowUp);
        if running {
            side.begin_run();
        }
        type_text(&mut side, QUESTION);
        assert_eq!(side.handle_key(ctrl('c')), SideAction::Consumed);
        side.handle_key(ctrl('z'));
        assert_eq!(side.take_draft(), QUESTION);
        assert_eq!(side.handle_key(ctrl('c')), then);
    }

    #[test_case(SideFooter::FollowUp, true ; "follow_up_clears")]
    #[test_case(SideFooter::Ask, false ; "ask_has_nothing_to_clear")]
    fn the_clear_chord_belongs_to_a_follow_up(footer: SideFooter, clears: bool) {
        let mut side = window(footer);
        let action = side.handle_key(key::CLEAR_BTW.to_key_event());
        assert_eq!(action == SideAction::Clear, clears);
    }

    #[test_case(SideFooter::Copy, key(KeyCode::Char('y')) ; "copy_y")]
    #[test_case(SideFooter::FollowUp, ctrl('y') ; "follow_up_ctrl_y")]
    fn copy_takes_the_whole_answer(footer: SideFooter, key_event: KeyEvent) {
        let mut side = answered(footer);
        assert_eq!(
            side.handle_key(key_event),
            SideAction::Copy(ANSWER.to_owned())
        );
    }

    fn request(prompt: u64) -> TokenUsage {
        TokenUsage {
            input: INPUT_TOKENS,
            cache_read: prompt - INPUT_TOKENS,
            output: OUTPUT_TOKENS,
            ..Default::default()
        }
    }

    /// Each request resends the conversation, so the line names the last
    /// request's context once and counts the requests rather than adding
    /// their prompts up.
    #[test_case(1, Billing::Api, "1 request", "$0.02" ; "one_billed_request")]
    #[test_case(3, Billing::Api, "3 requests", "$0.06" ; "three_billed_requests")]
    #[test_case(2, Billing::Subscription, "2 requests", "$0.04" ; "covered_requests")]
    fn finishing_a_run_says_what_it_cost(
        requests: u64,
        billing: Billing,
        shown_requests: &str,
        cost: &str,
    ) {
        let mut side = window(SideFooter::FollowUp);
        side.begin_run();
        for growth in 0..requests {
            side.record_request(request(PROMPT_TOKENS + growth), Some(REQUEST_COST), billing);
        }
        side.finish_run();
        assert!(!side.is_running());
        let note = side.chat().last_message_text();
        let last = request(PROMPT_TOKENS + requests - 1).context_tokens();
        let mark = match billing {
            Billing::Api => "",
            Billing::Subscription => NOT_BILLED_MARK,
        };
        for part in [
            format!("{}{CONTEXT_SUFFIX}", format_tokens(last)),
            shown_requests.to_owned(),
            format!("{}{TOKENS_OUT}", format_tokens(OUTPUT_TOKENS * requests)),
            format!("{mark}{cost}"),
        ] {
            assert!(note.contains(&part), "{note} must name {part}");
        }
        let summed = format_tokens(PROMPT_TOKENS * requests);
        assert!(
            requests == 1 || !note.contains(&summed),
            "{note} must not add the prompts up"
        );
    }

    #[test]
    fn a_run_that_never_reached_the_provider_says_only_how_long_it_took() {
        let mut side = window(SideFooter::FollowUp);
        side.begin_run();
        side.finish_run();
        let note = side.chat().last_message_text();
        assert!(
            !note.contains(SUMMARY_SEPARATOR),
            "{note} must be the duration alone"
        );
    }

    #[test]
    fn the_header_stays_pinned_above_a_scrolled_transcript() {
        let mut side = answered(SideFooter::FollowUp);
        for row in 0..FILLER_ROWS {
            side.push_notice(format!("filler {row}"));
        }
        assert_eq!(
            side.set_header(vec![HEADER_TOP.to_owned(), HEADER_FORK.to_owned()]),
            Dirty::YES
        );
        assert_eq!(
            side.set_header(vec![HEADER_TOP.to_owned(), HEADER_FORK.to_owned()]),
            Dirty::NO
        );
        for code in [KeyCode::End, KeyCode::PageUp] {
            side.handle_key(key(code));
            let rows = rows_under_title(&mut side);
            assert!(rows[0].contains(HEADER_TOP), "{rows:?}");
            assert!(rows[1].contains(HEADER_FORK), "{rows:?}");
        }
    }

    #[test]
    fn an_empty_window_shows_no_start_screen() {
        let mut side = window(SideFooter::Ask);
        let screen = buffer_text(&draw(&mut side, WIDE));
        assert!(!screen.contains(crate::splash::TAGLINE), "{screen}");
    }

    #[test]
    fn no_header_leaves_the_transcript_at_the_top() {
        let mut side = answered(SideFooter::Observe);
        let rows = rows_under_title(&mut side);
        assert!(rows[0].contains(ANSWER), "{rows:?}");
    }

    fn rows_under_title(side: &mut SideTranscript) -> Vec<String> {
        let cells: Vec<char> = buffer_text(&draw(side, WIDE)).chars().collect();
        cells
            .chunks(usize::from(WIDE))
            .map(|row| row.iter().collect::<String>())
            .skip_while(|row| !row.contains(TITLE.trim()))
            .skip(1)
            .collect()
    }

    #[test]
    fn the_footer_answers_a_click() {
        let mut side = answered(SideFooter::Observe);
        draw(&mut side, WIDE);
        let close = side.footer_hit(0).as_position();
        mouse(&mut side, MouseEventKind::Down(MouseButton::Left), close);
        assert_eq!(
            mouse(&mut side, MouseEventKind::Up(MouseButton::Left), close),
            SideAction::Close
        );
        assert!(!side.is_open());
    }

    #[test]
    fn a_sweep_over_the_chat_is_copied() {
        let mut side = answered(SideFooter::Observe);
        let buffer = draw(&mut side, WIDE);
        let start = find(&buffer, ANSWER).expect(ANSWER_ROW_MISSING);
        let end = Position::new(start.x + SWEPT_CHARS as u16, start.y);
        mouse(&mut side, MouseEventKind::Down(MouseButton::Left), start);
        mouse(&mut side, MouseEventKind::Drag(MouseButton::Left), end);
        let SideAction::CopySelection(text) =
            mouse(&mut side, MouseEventKind::Up(MouseButton::Left), end)
        else {
            panic!("a sweep must hand back what it covers");
        };
        assert!(
            !text.is_empty() && ANSWER.starts_with(text.trim()),
            "{text}"
        );
        assert_eq!(
            side.handle_key(ctrl('c')),
            SideAction::CopySelection(text),
            "the sweep stands for the copy chord"
        );
    }

    fn newline() -> KeyEvent {
        KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT)
    }

    #[test]
    fn a_new_line_goes_out_with_the_line_before_it() {
        let mut side = window(SideFooter::FollowUp);
        type_text(&mut side, QUESTION);
        assert_eq!(side.handle_key(newline()), SideAction::Consumed);
        type_text(&mut side, LATER);
        assert_eq!(
            submitted(side.handle_key(key(KeyCode::Enter))),
            Some(format!("{QUESTION}\n{LATER}")),
            "{NOT_SENT_WHOLE}"
        );
    }

    #[test]
    fn a_long_paste_folds_into_a_chip_and_goes_out_whole() {
        let mut side = window(SideFooter::FollowUp);
        assert!(side.handle_text(PASTED, true));
        let screen = buffer_text(&draw(&mut side, WIDE));
        assert!(screen.contains(PASTE_CHIP), "{NOT_DRAWN}: {PASTE_CHIP}");
        assert_eq!(
            submitted(side.handle_key(key(KeyCode::Enter))).as_deref(),
            Some(PASTED),
            "{NOT_SENT_WHOLE}"
        );
    }

    #[test]
    fn enter_on_a_chip_opens_it() {
        let mut side = window(SideFooter::FollowUp);
        side.handle_text(PASTED, true);
        for _ in 0..2 {
            side.handle_key(key(KeyCode::Left));
        }
        assert!(matches!(
            side.handle_key(key(KeyCode::Enter)),
            SideAction::EditPaste(_)
        ));
    }

    #[test_case(key::QUIT.to_key_event(), QUESTION ; "copy_keeps_it")]
    #[test_case(key::CUT.to_key_event(), "" ; "cut_takes_it")]
    fn a_selection_in_the_draft_goes_to_the_clipboard(chord: KeyEvent, left: &str) {
        let mut side = window(SideFooter::FollowUp);
        type_text(&mut side, QUESTION);
        side.handle_key(KeyEvent::new(KeyCode::Home, KeyModifiers::SHIFT));
        assert_eq!(
            side.handle_key(chord),
            SideAction::Copy(QUESTION.to_owned())
        );
        assert_eq!(side.input_text(), left);
    }

    #[test]
    fn up_and_down_recall_the_questions_sent() {
        let mut side = window(SideFooter::FollowUp);
        type_text(&mut side, QUESTION);
        side.handle_key(key(KeyCode::Enter));
        type_text(&mut side, LATER);
        side.handle_key(key(KeyCode::Up));
        assert_eq!(side.input_text(), QUESTION);
        side.handle_key(key(KeyCode::Down));
        assert_eq!(side.input_text(), LATER);
    }

    #[test]
    fn the_composer_grows_but_leaves_the_transcript_rows() {
        let mut side = window(SideFooter::FollowUp);
        draw(&mut side, WIDE);
        let empty = side.composer_area().expect("composer drawn").height;
        type_text(&mut side, QUESTION);
        side.handle_key(newline());
        type_text(&mut side, LATER);
        draw(&mut side, WIDE);
        let two_lines = side.composer_area().expect("composer drawn").height;
        assert!(two_lines > empty, "{two_lines} rows must outgrow {empty}");
        for _ in 0..TALL_DRAFT_LINES {
            side.handle_key(newline());
        }
        draw(&mut side, WIDE);
        assert!(side.body.height >= MIN_TRANSCRIPT_ROWS, "{:?}", side.body);
    }

    #[test]
    fn a_drag_over_the_draft_is_copied_on_release() {
        let mut side = window(SideFooter::FollowUp);
        type_text(&mut side, LATER);
        let buffer = draw(&mut side, WIDE);
        let start = find(&buffer, LATER).expect("draft drawn");
        let end = Position::new(start.x + LATER.len() as u16, start.y);
        mouse(&mut side, MouseEventKind::Down(MouseButton::Left), start);
        mouse(&mut side, MouseEventKind::Drag(MouseButton::Left), end);
        assert_eq!(
            mouse(&mut side, MouseEventKind::Up(MouseButton::Left), end),
            SideAction::CopySelection(LATER.to_owned())
        );
    }

    #[test]
    fn a_question_put_back_keeps_its_chip() {
        let mut side = window(SideFooter::FollowUp);
        side.begin_run();
        side.handle_text(PASTED, true);
        assert_eq!(side.handle_key(key(KeyCode::Enter)), SideAction::Consumed);
        side.unqueue();
        assert!(side.composer_mut().has_pastes());
        assert_eq!(side.input_text().trim_end(), PASTED);
    }
}
