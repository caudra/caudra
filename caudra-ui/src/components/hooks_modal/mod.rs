//! `/hooks`: the session's hooks, when each fires next and how its last firing went, with
//! pause, disarm and one hook's history. Requests go out through the app, and the mirror's
//! events redraw the modal.

pub(crate) mod transcript;

use std::sync::Arc;

use caudra_grab::grab_scope;
use caudra_hooks::limits::ROLLING_WINDOW_MS;
use caudra_hooks::meta::TriggerKind;
use caudra_hooks::request::{HookError, HookRequest, HookResponse};
use caudra_hooks::snapshot::{
    ArmOrigin, Availability, FiringSummary, HookSnapshot, HookState, HookStatus, PauseSource,
};
use crossterm::event::{KeyCode, KeyEvent, MouseEvent, MouseEventKind};
use jiff::Timestamp;
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::components::docs_link::DocsTopic;
use crate::components::modal::Modal;
use crate::components::scrollbar::{Scrollbar, ScrollbarMouse};
use crate::components::{ModalScroll, Overlay, escape_terminal_controls, format_elapsed};
use crate::repaint::Cadence;
use crate::theme::{self, Theme};

const TITLE: &str = " Hooks ";
const WIDTH_PERCENT: u16 = 72;
const MAX_HEIGHT_PERCENT: u16 = 82;
const H_PAD: u16 = 2;
const HISTORY_LIMIT: usize = 20;
const MILLIS_PER_SECOND: i64 = 1_000;
pub(crate) const LOADING: &str = "The hooks runtime is starting.";
pub(crate) const EMPTY: &str = "No hooks yet. Ask the model to arm one.";
pub(crate) const RULE: &str = "A hook belongs to one session and acts only while that session is open. An app runs with no session open, or has a UI or webhook.";
pub(crate) const PAUSE_LABEL: &str = "p";
pub(crate) const DISARM_LABEL: &str = "d";
pub(crate) const HISTORY_LABEL: &str = "Enter";
const PAUSE_KEY: char = 'p';
const DISARM_KEY: char = 'd';
const ARMED_GLYPH: &str = "\u{25cf}";
const DISARMED_GLYPH: &str = "\u{25cb}";
const FAILED_GLYPH: &str = "\u{2717}";
const SEPARATOR: &str = " \u{b7} ";
const RUNNING: &str = "Running";
const PAUSED_PREFIX: &str = "Paused";
const UNATTENDED: &str = " unattended turns";
const TURNS_THIS_HOUR: &str = " turns this hour";
const NEXT_PREFIX: &str = "next ";
const LAST_PREFIX: &str = "last ";
const NEVER_FIRED: &str = "never fired";
const CANNOT_LOAD: &str = "cannot load: ";
const EXPIRED: &str = "expired";
const NEEDS_APPROVAL_HINT: &str = ", d arms it again once you approve";
const EVENT_SEPARATOR: &str = ", ";
const AGO_SUFFIX: &str = " ago";
const IN_PREFIX: &str = "in ";
const HISTORY_HEADING: &str = "History of ";
const NO_FIRINGS: &str = "No firings yet.";
const INDENT: &str = "  ";
const FOOTER: &str = "\u{2191}\u{2193} select \u{b7} Enter history \u{b7} d disarm or arm \u{b7} p pause or resume \u{b7} Esc close";

#[derive(Debug, PartialEq)]
pub enum HooksAction {
    None,
    Close,
    Request(HookRequest),
    Flash(String),
}

/// The firings `name` answered with.
struct History {
    name: String,
    firings: Vec<FiringSummary>,
}

pub struct HooksModal {
    /// The clock the next frame tells times against, instead of the wall clock.
    pub(crate) fixed_now: Option<i64>,
    open: bool,
    /// Open, waiting for the runtime to boot.
    booting: bool,
    /// The hook the selection lands on once the mirror lists it.
    focus: Option<String>,
    state: Arc<HookState>,
    selected: usize,
    history: Option<History>,
    scroll: ModalScroll,
    scrollbar: Scrollbar,
    popup: Rect,
}

impl HooksModal {
    pub fn new() -> Self {
        Self {
            fixed_now: None,
            open: false,
            booting: false,
            focus: None,
            state: Arc::default(),
            selected: 0,
            history: None,
            scroll: ModalScroll::new_top(),
            scrollbar: Scrollbar::default(),
            popup: Rect::default(),
        }
    }

    pub fn open(&mut self, state: Arc<HookState>, focus: Option<&str>) {
        self.open = true;
        self.booting = false;
        self.focus = focus.map(str::to_owned);
        self.history = None;
        self.scroll.reset();
        self.sync(state);
    }

    pub fn open_booting(&mut self, focus: Option<&str>) {
        self.open = true;
        self.booting = true;
        self.focus = focus.map(str::to_owned);
        self.history = None;
        self.scroll.reset();
    }

    pub fn awaits_boot(&self) -> bool {
        self.open && self.booting
    }

    pub fn booted(&mut self, state: Arc<HookState>) {
        self.booting = false;
        self.sync(state);
    }

    /// Takes the mirror's latest, keeping the selection on the hook it was on.
    pub fn sync(&mut self, state: Arc<HookState>) {
        let selected = self.selected_hook().map(|hook| hook.name.clone());
        self.state = state;
        let wanted = self.focus.take().or(selected);
        if let Some(index) = wanted.and_then(|name| self.index_of(&name)) {
            self.selected = index;
        }
        self.selected = self.selected.min(self.state.hooks.len().saturating_sub(1));
    }

    pub fn apply_response(
        &mut self,
        request: &HookRequest,
        response: Result<HookResponse, HookError>,
    ) -> HooksAction {
        match (request, response) {
            (
                HookRequest::History {
                    name: Some(name), ..
                },
                Ok(HookResponse::Firings(firings)),
            ) => {
                self.history = Some(History {
                    name: name.clone(),
                    firings,
                });
                HooksAction::None
            }
            (_, Ok(_)) => HooksAction::None,
            (_, Err(error)) => HooksAction::Flash(error.to_string()),
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn close(&mut self) {
        self.open = false;
        self.booting = false;
        self.focus = None;
        self.history = None;
        self.scroll.reset();
        self.scrollbar = Scrollbar::default();
        self.popup = Rect::default();
    }

    pub fn contains(&self, pos: Position) -> bool {
        self.popup.contains(pos)
    }

    pub fn scroll(&mut self, delta: i32) {
        self.scroll.scroll(delta);
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> HooksAction {
        match key.code {
            KeyCode::Esc if self.history.is_some() => {
                self.history = None;
                HooksAction::None
            }
            KeyCode::Esc | KeyCode::Char('q') => HooksAction::Close,
            KeyCode::Up | KeyCode::Char('k') => self.step(-1),
            KeyCode::Down | KeyCode::Char('j') => self.step(1),
            KeyCode::PageUp => {
                self.scroll.scroll(-i32::from(self.scroll_page()));
                HooksAction::None
            }
            KeyCode::PageDown => {
                self.scroll.scroll(i32::from(self.scroll_page()));
                HooksAction::None
            }
            KeyCode::Enter => self.history_request(),
            KeyCode::Char(PAUSE_KEY) => self.pause_request(),
            KeyCode::Char(DISARM_KEY) => self.arming_request(),
            _ => HooksAction::None,
        }
    }

    pub fn handle_mouse(&mut self, event: MouseEvent) -> HooksAction {
        match self.scrollbar.handle(&event) {
            ScrollbarMouse::Ignored => {}
            ScrollbarMouse::Consumed => return HooksAction::None,
            ScrollbarMouse::ScrollTo(top) => {
                self.scroll.scroll_to(top as u16);
                return HooksAction::None;
            }
        }
        match event.kind {
            MouseEventKind::ScrollUp => self.scroll(-1),
            MouseEventKind::ScrollDown => self.scroll(1),
            _ => {}
        }
        HooksAction::None
    }

    fn scroll_page(&self) -> u16 {
        self.popup.height.saturating_sub(2).max(1)
    }

    fn index_of(&self, name: &str) -> Option<usize> {
        self.state.hooks.iter().position(|hook| hook.name == name)
    }

    fn selected_hook(&self) -> Option<&HookSnapshot> {
        self.state.hooks.get(self.selected)
    }

    fn step(&mut self, delta: isize) -> HooksAction {
        let last = self.state.hooks.len().saturating_sub(1);
        self.selected = self.selected.saturating_add_signed(delta).min(last);
        if self.history.as_ref().is_some_and(|history| {
            Some(history.name.as_str()) != self.selected_hook().map(|hook| hook.name.as_str())
        }) {
            self.history = None;
        }
        HooksAction::None
    }

    fn history_request(&self) -> HooksAction {
        self.selected_hook().map_or(HooksAction::None, |hook| {
            HooksAction::Request(HookRequest::History {
                name: Some(hook.name.clone()),
                fire_id: None,
                limit: Some(HISTORY_LIMIT),
            })
        })
    }

    fn pause_request(&self) -> HooksAction {
        HooksAction::Request(match self.state.session.controls.pause {
            Some(_) => HookRequest::Resume,
            None => HookRequest::Pause {
                by: PauseSource::User,
            },
        })
    }

    fn arming_request(&self) -> HooksAction {
        let Some(hook) = self.selected_hook() else {
            return HooksAction::None;
        };
        HooksAction::Request(match hook.armed {
            Some(_) => HookRequest::Disarm {
                name: hook.name.clone(),
            },
            None => HookRequest::Arm {
                name: hook.name.clone(),
                spec: None,
                args: None,
                origin: ArmOrigin::Manual,
            },
        })
    }

    pub fn view(&mut self, frame: &mut Frame, area: Rect) -> Rect {
        if !self.open {
            return Rect::default();
        }
        grab_scope!("hooks_modal", area);
        let theme = theme::current();
        let now = self.fixed_now.unwrap_or_else(now_ms);
        let width = Modal::inner_width(area.width, WIDTH_PERCENT).saturating_sub(H_PAD * 2);
        let (lines, selected_row) = self.lines(now, width, &theme);
        let total = u16::try_from(lines.len()).unwrap_or(u16::MAX);
        let modal = Modal {
            title: TITLE,
            width_percent: WIDTH_PERCENT,
            max_height_percent: MAX_HEIGHT_PERCENT,
        };
        let (popup, inner) = modal.render(frame, area, total);
        let padded = Rect {
            x: inner.x.saturating_add(H_PAD),
            width: inner.width.saturating_sub(H_PAD.saturating_mul(2)),
            ..inner
        };
        self.scroll.update_dimensions(total, padded.height);
        if let Some(row) = selected_row {
            self.scroll.reveal(row, 1);
        }
        let offset = self.scroll.offset();
        frame.render_widget(
            Paragraph::new(lines)
                .style(Style::new().fg(theme.foreground))
                .scroll((offset, 0)),
            padded,
        );
        self.scrollbar.draw(frame, inner, total, offset);
        self.popup = popup;
        popup
    }

    /// Every line the modal draws `width` columns wide, and the row of the selected hook.
    fn lines(&self, now: i64, width: u16, theme: &Theme) -> (Vec<Line<'static>>, Option<u16>) {
        if self.booting {
            return (vec![dim(LOADING, theme)], None);
        }
        let mut lines = vec![session_line(&self.state, now, theme), Line::default()];
        if self.state.hooks.is_empty() {
            lines.push(dim(EMPTY, theme));
        }
        let mut selected_row = None;
        for (index, hook) in self.state.hooks.iter().enumerate() {
            let selected = index == self.selected;
            if selected {
                selected_row = u16::try_from(lines.len()).ok();
            }
            lines.push(hook_line(hook, now, selected, theme));
            if !selected {
                continue;
            }
            if !hook.description.is_empty() {
                lines.push(dim(
                    &format!("{INDENT}{}", escape_terminal_controls(&hook.description)),
                    theme,
                ));
            }
            if let Some(history) = self
                .history
                .as_ref()
                .filter(|history| history.name == hook.name)
            {
                lines.extend(history_lines(history, now, theme));
            }
        }
        lines.push(Line::default());
        lines.extend(
            word_wrapped(RULE, width)
                .iter()
                .map(|line| dim(line, theme)),
        );
        lines.push(dim(FOOTER, theme));
        (lines, selected_row)
    }
}

impl Default for HooksModal {
    fn default() -> Self {
        Self::new()
    }
}

impl Overlay for HooksModal {
    fn docs_topic(&self) -> Option<DocsTopic> {
        Some(DocsTopic::Hooks)
    }

    fn is_open(&self) -> bool {
        self.open
    }

    fn close(&mut self) {
        self.close();
    }

    /// Countdowns and ages are told against the clock.
    fn cadence(&self) -> Cadence {
        Cadence::when(self.open, Cadence::CLOCK)
    }
}

fn now_ms() -> i64 {
    Timestamp::now().as_millisecond()
}

/// `text` broken at spaces into lines at most `width` columns wide, where its words allow.
fn word_wrapped(text: &str, width: u16) -> Vec<String> {
    let width = usize::from(width);
    let mut lines: Vec<String> = Vec::new();
    for word in text.split(' ') {
        match lines.last_mut() {
            Some(line) if line.width() + 1 + word.width() <= width => {
                line.push(' ');
                line.push_str(word);
            }
            _ => lines.push(word.to_owned()),
        }
    }
    lines
}

fn dim(text: &str, theme: &Theme) -> Line<'static> {
    Line::from(Span::styled(text.to_owned(), theme.status_dim))
}

/// `in 5m00s` or `2m10s ago`.
fn relative(at: i64, now: i64) -> String {
    let span = format_elapsed((at - now).unsigned_abs() / MILLIS_PER_SECOND.unsigned_abs());
    match at >= now {
        true => format!("{IN_PREFIX}{span}"),
        false => format!("{span}{AGO_SUFFIX}"),
    }
}

/// `Running · 2/10 unattended turns · 3/30 turns this hour`, or who paused the session's hooks
/// and why.
fn session_line(state: &HookState, now: i64, theme: &Theme) -> Line<'static> {
    let session = &state.session;
    let controls = &session.controls;
    let status = match &controls.pause {
        Some(latch) => Span::styled(
            format!(
                "{PAUSED_PREFIX} {}{SEPARATOR}{}",
                relative(latch.at, now),
                escape_terminal_controls(&latch.reason)
            ),
            theme.tool_warning,
        ),
        None => Span::styled(RUNNING, theme.tool_success),
    };
    Line::from(vec![
        status,
        Span::styled(
            format!(
                "{SEPARATOR}{}/{}{UNATTENDED}{SEPARATOR}{}/{}{TURNS_THIS_HOUR}",
                controls.unattended.count,
                session.max_unattended_turns,
                controls
                    .turn_window
                    .turns
                    .iter()
                    .filter(|at| now - **at < ROLLING_WINDOW_MS)
                    .count(),
                session.turns_per_hour,
            ),
            theme.status_dim,
        ),
    ])
}

/// `● name  idle · next in 5m00s · last completed 2m ago`.
fn hook_line(hook: &HookSnapshot, now: i64, selected: bool, theme: &Theme) -> Line<'static> {
    let (glyph, glyph_style) = match (&hook.availability, hook.status, hook.armed) {
        (Availability::Invalid { .. }, ..) | (_, HookStatus::Failed, _) => {
            (FAILED_GLYPH, theme.tool_error)
        }
        (Availability::NeedsApproval { .. }, ..) => (DISARMED_GLYPH, theme.tool_warning),
        (_, _, Some(_)) => (ARMED_GLYPH, theme.tool_success),
        (_, _, None) => (DISARMED_GLYPH, theme.tool_dim),
    };
    let name_style = match selected {
        true => theme.item_selected,
        false => theme.accent,
    };
    let mut detail = vec![events_text(hook), status_text(hook.status, now)];
    match &hook.availability {
        Availability::Invalid { reason } => {
            detail.push(format!("{CANNOT_LOAD}{}", escape_terminal_controls(reason)));
        }
        Availability::Expired => {
            detail.push(EXPIRED.into());
            detail.push(last_outcome(hook.last_firing.as_ref(), now));
        }
        Availability::NeedsApproval { reason } => {
            detail.push(format!(
                "{}{NEEDS_APPROVAL_HINT}",
                escape_terminal_controls(reason)
            ));
            detail.push(last_outcome(hook.last_firing.as_ref(), now));
        }
        Availability::Armed | Availability::Available => {
            detail.extend(next_firing(hook, now).map(|next| format!("{NEXT_PREFIX}{next}")));
            detail.push(last_outcome(hook.last_firing.as_ref(), now));
        }
    }
    Line::from(vec![
        Span::styled(format!("{glyph} "), glyph_style),
        Span::styled(escape_terminal_controls(&hook.name), name_style),
        Span::styled(
            format!("{INDENT}{}", detail.join(SEPARATOR)),
            theme.status_dim,
        ),
    ])
}

/// The events the hook fires on, each once.
fn events_text(hook: &HookSnapshot) -> String {
    let mut kinds = Vec::new();
    for kind in hook
        .triggers
        .iter()
        .map(|trigger| trigger_text(trigger.kind))
    {
        if !kinds.contains(&kind) {
            kinds.push(kind);
        }
    }
    kinds.join(EVENT_SEPARATOR)
}

fn status_text(status: HookStatus, now: i64) -> String {
    match status {
        HookStatus::Idle => "idle".into(),
        HookStatus::Running => "running".into(),
        HookStatus::Queued { waiting } => format!("{waiting} queued"),
        HookStatus::Deferred { until } => format!("deferred, {}", relative(until, now)),
        HookStatus::BackingOff { until } => format!("backing off, {}", relative(until, now)),
        HookStatus::Paused => "paused".into(),
        HookStatus::Failed => "failed".into(),
    }
}

/// The soonest schedule or pending `after` delay, with the trigger it belongs to.
fn next_firing(hook: &HookSnapshot, now: i64) -> Option<String> {
    hook.triggers
        .iter()
        .filter_map(|trigger| {
            let at = [trigger.next_due, trigger.after_until]
                .into_iter()
                .flatten()
                .min()?;
            Some((at, trigger.kind))
        })
        .min_by_key(|(at, _)| *at)
        .map(|(at, kind)| format!("{} {}", trigger_text(kind), relative(at, now)))
}

fn last_outcome(firing: Option<&FiringSummary>, now: i64) -> String {
    let Some(firing) = firing else {
        return NEVER_FIRED.into();
    };
    let at = firing
        .finished_at
        .or(firing.started_at)
        .unwrap_or(firing.queued_at);
    format!("{LAST_PREFIX}{} {}", firing.status, relative(at, now))
}

fn history_lines(history: &History, now: i64, theme: &Theme) -> Vec<Line<'static>> {
    let mut lines = vec![Line::from(Span::styled(
        format!(
            "{INDENT}{HISTORY_HEADING}{}",
            escape_terminal_controls(&history.name)
        ),
        theme.keybind_key,
    ))];
    if history.firings.is_empty() {
        lines.push(dim(&format!("{INDENT}{INDENT}{NO_FIRINGS}"), theme));
    }
    for firing in &history.firings {
        let style = match firing.error {
            Some(_) => theme.tool_error,
            None => theme.status_dim,
        };
        let why = firing
            .error
            .as_ref()
            .map(|error| error.message.as_str())
            .or(firing.reason.as_deref())
            .map(|why| format!("{SEPARATOR}{}", escape_terminal_controls(why)))
            .unwrap_or_default();
        lines.push(Line::from(Span::styled(
            format!(
                "{INDENT}{INDENT}{} {}{SEPARATOR}{}{why}",
                trigger_text(firing.trigger),
                firing.status,
                relative(firing.queued_at, now),
            ),
            style,
        )));
    }
    lines
}

fn trigger_text(kind: TriggerKind) -> &'static str {
    match kind {
        TriggerKind::Armed => "armed",
        TriggerKind::Idle => "idle",
        TriggerKind::NeedsInput => "needs_input",
        TriggerKind::GoalFinished => "goal_finished",
        TriggerKind::MessageReceived => "message_received",
        TriggerKind::WorkFinished => "work_finished",
        TriggerKind::CommissionFinished => "commission_finished",
        TriggerKind::Schedule => "schedule",
    }
}

#[cfg(test)]
mod tests {
    use caudra_hooks::limits::ActingMarks;
    use caudra_hooks::snapshot::TriggerView;
    use caudra_hooks::spec::HookKind;
    use test_case::test_case;

    use super::*;

    const NOW: i64 = 1_700_000_000_000;
    const NARROW: u16 = 40;
    const NAME: &str = "standup";
    const STOPPED: &str = "needs approval: armed under yolo";

    fn hook(availability: Availability) -> HookSnapshot {
        let trigger = |kind| TriggerView {
            index: 0,
            kind,
            next_due: None,
            after_until: None,
        };
        HookSnapshot {
            name: NAME.into(),
            description: String::new(),
            kind: HookKind::Prompt,
            digest: String::new(),
            availability,
            armed: None,
            args: None,
            declared_args: Vec::new(),
            status: HookStatus::Idle,
            last_firing: None,
            triggers: vec![
                trigger(TriggerKind::Idle),
                trigger(TriggerKind::Schedule),
                trigger(TriggerKind::Idle),
            ],
            limits: None,
            limiter: ActingMarks::default(),
            host_functions: Vec::new(),
            expires_at: None,
        }
    }

    fn text(hooks: Vec<HookSnapshot>) -> String {
        let mut modal = HooksModal::new();
        modal.open(
            Arc::new(HookState {
                hooks,
                ..HookState::default()
            }),
            None,
        );
        let (lines, _) = modal.lines(NOW, u16::MAX, &theme::current());
        lines
            .iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test_case(Vec::new(), &[EMPTY]; "an_empty_list_says_how_to_arm_one")]
    #[test_case(
        vec![hook(Availability::NeedsApproval { reason: STOPPED.into() })],
        &["idle, schedule", STOPPED, NEEDS_APPROVAL_HINT];
        "a_stopped_hook_shows_its_events_and_why_it_needs_approval"
    )]
    fn the_modal_lists(hooks: Vec<HookSnapshot>, expected: &[&str]) {
        let text = text(hooks);
        for needle in expected {
            assert!(text.contains(needle), "{needle:?} missing from {text}");
        }
    }

    #[test_case(Vec::new(); "no_hooks")]
    #[test_case(vec![hook(Availability::Available)]; "a_hook")]
    fn the_rule_shows_whole_in_a_narrow_modal(hooks: Vec<HookSnapshot>) {
        let mut modal = HooksModal::new();
        modal.open(
            Arc::new(HookState {
                hooks,
                ..HookState::default()
            }),
            None,
        );

        let (lines, _) = modal.lines(NOW, NARROW, &theme::current());

        let rule: Vec<String> = lines
            .iter()
            .map(|line| line.to_string())
            .filter(|line| !line.is_empty() && RULE.contains(line.as_str()))
            .collect();
        assert!(rule.iter().all(|line| line.width() <= usize::from(NARROW)));
        assert_eq!(rule.join(" "), RULE);
    }
}
