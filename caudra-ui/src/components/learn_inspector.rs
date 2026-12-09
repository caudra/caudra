//! `/learn`: the project's learning runs, newest first, in a list beside the
//! selected run's detail: what it changed, each change's diff, and what it
//! dropped. Reads and writes go through the app, which answers on a later
//! tick.

use std::collections::BTreeMap;
use std::mem;

use caudra_agent::learning::apply::{Dropped, RunCounts};
use caudra_agent::learning::dream::report::{CUES_TARGET, VERIFIED_TARGET};
use caudra_agent::learning::pump::{
    CONFLICT, DEFERRED, FAILED, LEARNED, MAX_DREAMS_PER_DAY, MAX_RUNS_PER_DAY, PARTIAL,
};
use caudra_agent::learning::skills::SKILL_TARGET;
use caudra_agent::learning::targets::bullets;
use caudra_config::LearningTarget;
use caudra_diff::{DiffLine, compute_hunks, span_text};
use caudra_grab::grab_scope;
use caudra_providers::token_label;
use caudra_storage::learning::{DREAM, LearningProject, LearningRun, Proposal, StoredEdit};
use caudra_workbench::PointerShape;
use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::components::docs_link::DocsTopic;
use crate::components::modal::{Modal, Panes};
use crate::components::scrollbar::{Scrollbar, ScrollbarMouse};
use crate::components::{
    Hint, HintBar, ModalScroll, Overlay, escape_terminal_controls, format_elapsed, hanging_spans,
    hover_style,
};
use crate::pointer;
use crate::theme::{self, Theme};

const TITLE: &str = " Learning ";
const WIDTH_PERCENT: u16 = 90;
const MAX_HEIGHT_PERCENT: u16 = 85;
/// The run list beside the selected run's detail, or over it on a narrow
/// terminal.
const PANES: Panes = Panes {
    first_percent: 42,
    first_min_cols: 52,
    second_min_cols: 40,
    stacked_percent: 60,
};
/// Three header lines and the blank row under them.
const HEADER_ROWS: u16 = 4;
const FOOTER_ROWS: u16 = 1;
const H_PAD: u16 = 1;
/// The detail's last column, which its scrollbar takes.
const SCROLLBAR_COLS: u16 = 1;
const MILLIS_PER_SECOND: i64 = 1_000;
const RUN_TIME_FORMAT: &str = "%m-%d %H:%M";
const SELECTED_MARK: &str = "\u{25b8} ";
const UNSELECTED_MARK: &str = "  ";
const COLUMN_GAP: &str = "  ";
/// The widest outcome a run row shows, `no changes`.
const OUTCOME_COLS: usize = 10;
const DETAIL_INDENT: &str = "    ";
const DROPPED_INDENT: &str = "  ";
const SEPARATOR: &str = " \u{b7} ";
const STATE_LABEL: &str = "Learning  ";
const PROJECT_LABEL: &str = "Project   ";
const DAY_LABEL: &str = "Past day  ";
const STATE_ON: &str = "on";
const STATE_PAUSED: &str = "paused";
const STATE_OFF_HERE: &str = "off in this session";
const LAST_RUN: &str = "last run ";
const AGO: &str = " ago";
const NEVER_RUN: &str = "never run";
const LEARNER_COUNT: &str = "learner runs ";
const DREAM_COUNT: &str = "dreams ";
const SHOWING: &str = "showing ";
const RUNNING: &str = "running";
const DREAMED: &str = "dreamed";
pub(crate) const LEARN_KIND: &str = "learn";
pub(crate) const DREAM_KIND: &str = "dream";
const LEARN_TITLE: &str = "Learner run";
const DREAM_TITLE: &str = "Dream";
const TOOK: &str = "took ";
const READING: &str = "Reading learning runs\u{2026}";
const READ_FAILED: &str = "Could not read learning runs: ";
pub(crate) const NO_RUNS: &str = "No learning runs yet.";
const NO_LEARNER_RUNS: &str = "No learner runs yet.";
const NO_DREAMS: &str = "No dreams yet.";
pub(crate) const NO_CHANGES: &str = "no changes";
const REVERTED_MARK: &str = "  reverted";
const PROPOSED_MARK: &str = "  proposed";
const REJECTED_MARK: &str = "  rejected";
const REFS: &str = " refs";
const ONE_REF: &str = " ref";
const ADDED: &str = "+ ";
const REMOVED: &str = "- ";
const UNCHANGED: &str = "  ";
const HUNK_GAP: &str = "\u{2026}";
pub(crate) const OP_LABEL: &str = "op ";
pub(crate) const NEW_NOTE: &str = "+ new note";
pub(crate) const REWROTE_NOTE: &str = "~ note rewritten";
pub(crate) const REMOVED_NOTE: &str = "- note removed";
const NEW_SKILL: &str = "+ new skill";
const PATCHED_SKILL: &str = "~ skill patched";
const REMOVED_SKILL: &str = "- skill removed";
pub(crate) const VERIFIED_NOTE: &str = "= note found still true";
const CHANGES_SECTION: &str = "Changes";
const DROPPED_SECTION: &str = "Dropped";
const PROPOSED: &str = "proposed";
const APPLIED: &str = "applied";
const IDENTICAL: &str = "already written";
const CONFLICTED: &str = "conflicted";
const SCREENED_OUT: &str = "screened out";
const FAILED_OPS: &str = "failed";
const AWAITING: &str = "awaiting review";
const INDEXED: &str = "index rows";
const DROPPED: &str = "dropped";
const KIND_SEPARATOR: &str = ", ";
pub(crate) const NOTHING_SELECTED: &str = "This run changed nothing to revert";
pub(crate) const ALREADY_REVERTED: &str = "That change is already reverted";
pub(crate) const RUN_ALREADY_REVERTED: &str = "Everything this run changed is already reverted";
pub(crate) const NOT_A_DREAM: &str = "Only a dream run reverts whole; u reverts one change";
pub(crate) const NOT_PROPOSED: &str = "Only a proposed change is accepted or rejected";
pub(crate) const STILL_PROPOSED: &str = "That change is only proposed: a accepts it, x rejects it";
pub(crate) const PAUSED_NO_RUN: &str = "Learning is paused for this project; press p to resume";
const TRANSCRIPT_TIP: &str = "Opens the selected run's transcript, as Enter does";
const LEARN_TIP: &str = "Runs the learner now, whatever the spacing between runs";
const DREAM_TIP: &str = "Starts a dream now, without a learner run first";
const FILTER_TIP: &str = "Shows all runs, only learner runs, or only dreams";
const REVERT_TIP: &str = "Reverts the selected change, or the whole dream operation it belongs to. U reverts a whole dream run. On a proposed change, a accepts it and x rejects it";
/// Fits the narrowest modal, so `Esc` is never the hint that is dropped.
const HINTS: &[Hint] = &[
    Hint::char("t", "open").tip(TRANSCRIPT_TIP),
    Hint::char("n", "learn").tip(LEARN_TIP),
    Hint::char("d", "dream").tip(DREAM_TIP),
    Hint::char("f", "filter").tip(FILTER_TIP),
    Hint::char("u", "revert").tip(REVERT_TIP),
    Hint::char("p", "pause"),
    Hint::key("Esc", KeyCode::Esc, "close"),
];

/// A run with what it changed, what it dropped, and what became of the
/// items it proposed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LearnRun {
    pub run: LearningRun,
    pub edits: Vec<StoredEdit>,
    pub dropped: Vec<Dropped>,
    pub counts: RunCounts,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct LearnSnapshot {
    pub project: String,
    pub state: Option<LearningProject>,
    pub runs: Vec<LearnRun>,
    /// Learner runs in the past day that count toward its cap.
    pub learner_runs_in_day: usize,
    /// Dreams in the past day that count toward their cap.
    pub dreams_in_day: usize,
}

impl LearnSnapshot {
    fn paused(&self) -> bool {
        self.state.as_ref().is_some_and(|state| state.paused)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LearnAction {
    Consumed,
    Close,
    RunNow,
    /// Dream without a learner run first.
    DreamNow,
    Revert(StoredEdit),
    /// Undo the dream operation this change belongs to, whole.
    RevertOp {
        run_id: i64,
        op: i64,
    },
    /// Undo every operation of this dream run.
    RevertRun(i64),
    /// Apply the dream operation this proposed change belongs to.
    AcceptOp {
        run_id: i64,
        op: i64,
    },
    /// Drop the dream operation this proposed change belongs to.
    RejectOp {
        run_id: i64,
        op: i64,
    },
    SetPaused(bool),
    /// Open this run's conversation.
    Transcript(i64),
    Flash(&'static str),
}

/// Which kind of run the list shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Filter {
    #[default]
    All,
    Learner,
    Dreams,
}

impl Filter {
    fn next(self) -> Self {
        match self {
            Self::All => Self::Learner,
            Self::Learner => Self::Dreams,
            Self::Dreams => Self::All,
        }
    }

    fn shows(self, run: &LearningRun) -> bool {
        match self {
            Self::All => true,
            Self::Learner => run.kind != DREAM,
            Self::Dreams => run.kind == DREAM,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::All => "all runs",
            Self::Learner => "learner runs",
            Self::Dreams => "dreams",
        }
    }

    fn empty(self) -> &'static str {
        match self {
            Self::All => NO_RUNS,
            Self::Learner => NO_LEARNER_RUNS,
            Self::Dreams => NO_DREAMS,
        }
    }
}

/// Lines wrapped to a pane's width, each with the change it belongs to.
struct Detail {
    width: u16,
    lines: Vec<Line<'static>>,
    edits: Vec<Option<usize>>,
}

impl Detail {
    /// Wraps `line` with every row after the first hung under the text that
    /// follows its first span.
    fn push(&mut self, line: Line<'static>, edit: Option<usize>) {
        let style = line.style;
        let mut spans = line.spans.into_iter();
        let prefix = spans.next().unwrap_or_default();
        for row in hanging_spans(prefix, spans.collect(), self.width) {
            self.lines.push(row.style(style));
            self.edits.push(edit);
        }
    }

    /// Wraps `spans` from the pane's first column.
    fn text(&mut self, spans: Vec<Span<'static>>) {
        let mut line = vec![Span::raw("")];
        line.extend(spans);
        self.push(Line::from(line), None);
    }

    fn section(&mut self, title: &'static str, theme: &Theme) {
        self.push(Line::default(), None);
        self.push(Line::styled(title, theme.keybind_key), None);
    }
}

pub(crate) struct LearnInspector {
    open: bool,
    /// A learner runs for the session in front.
    live: bool,
    snapshot: Option<Result<LearnSnapshot, String>>,
    filter: Filter,
    /// The selected run, counted among the runs the filter shows.
    run: usize,
    edit: usize,
    /// The selection moved, so the next frame scrolls the list or the detail
    /// only as far as it takes to show it.
    reveal_run: bool,
    reveal_edit: bool,
    list_scroll: ModalScroll,
    detail_scroll: ModalScroll,
    scrollbar: Scrollbar,
    footer: HintBar,
    pointer: Option<Position>,
    /// Where the last frame drew each pane, and the change each detail row
    /// belongs to.
    list_area: Rect,
    detail_area: Rect,
    detail_edits: Vec<Option<usize>>,
    popup: Rect,
}

impl LearnInspector {
    pub fn new() -> Self {
        Self {
            open: false,
            live: false,
            snapshot: None,
            filter: Filter::All,
            run: 0,
            edit: 0,
            reveal_run: false,
            reveal_edit: false,
            list_scroll: ModalScroll::new_top(),
            detail_scroll: ModalScroll::new_top(),
            scrollbar: Scrollbar::default(),
            footer: HintBar::default(),
            pointer: None,
            list_area: Rect::default(),
            detail_area: Rect::default(),
            detail_edits: Vec::new(),
            popup: Rect::default(),
        }
    }

    pub fn open(&mut self, live: bool) {
        *self = Self {
            open: true,
            live,
            ..Self::new()
        };
    }

    pub fn close(&mut self) {
        *self = Self::new();
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn contains(&self, pos: Position) -> bool {
        self.popup.contains(pos)
    }

    /// Lands a read, keeping the selected run and change where they still
    /// exist. A selection on the newest run follows a run that starts.
    pub fn fill(&mut self, snapshot: Result<LearnSnapshot, String>, live: bool) {
        let selected = self.selected_id();
        let on_newest = self.run == 0;
        self.live = live;
        self.snapshot = Some(snapshot);
        let run = match on_newest {
            true => 0,
            false => selected
                .and_then(|id| self.runs().iter().position(|run| run.run.id == id))
                .unwrap_or(0),
        };
        self.land(run, selected);
        self.edit = self.edit.min(
            self.selected_run()
                .map_or(0, |run| run.edits.len().saturating_sub(1)),
        );
    }

    /// The runs the filter shows.
    fn runs(&self) -> Vec<&LearnRun> {
        match &self.snapshot {
            Some(Ok(snapshot)) => snapshot
                .runs
                .iter()
                .filter(|run| self.filter.shows(&run.run))
                .collect(),
            _ => Vec::new(),
        }
    }

    fn selected_run(&self) -> Option<&LearnRun> {
        self.runs().get(self.run).copied()
    }

    fn selected_id(&self) -> Option<i64> {
        self.selected_run().map(|run| run.run.id)
    }

    fn selected_edit(&self) -> Option<&StoredEdit> {
        self.selected_run()?.edits.get(self.edit)
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> LearnAction {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return LearnAction::Close,
            KeyCode::Up | KeyCode::Char('k') => self.select(self.run.saturating_sub(1)),
            KeyCode::Down | KeyCode::Char('j') => self.select(self.run.saturating_add(1)),
            KeyCode::Left | KeyCode::Char('h') => self.pick_edit(self.edit.saturating_sub(1)),
            KeyCode::Right | KeyCode::Char('l') => self.pick_edit(self.edit.saturating_add(1)),
            KeyCode::Char('n') => return self.unless_paused(LearnAction::RunNow),
            KeyCode::Char('d') => return self.unless_paused(LearnAction::DreamNow),
            KeyCode::Char('f') => self.next_filter(),
            KeyCode::Char('u') => return self.revert(),
            KeyCode::Char('U') => return self.revert_run(),
            KeyCode::Char('a') => return self.settle(true),
            KeyCode::Char('x') => return self.settle(false),
            KeyCode::Enter | KeyCode::Char('t') => return self.transcript(),
            KeyCode::Char('p') => {
                if let Some(Ok(snapshot)) = &self.snapshot {
                    return LearnAction::SetPaused(!snapshot.paused());
                }
            }
            _ => {
                self.detail_scroll.handle_key(key);
            }
        }
        LearnAction::Consumed
    }

    fn unless_paused(&self, action: LearnAction) -> LearnAction {
        match &self.snapshot {
            Some(Ok(snapshot)) if snapshot.paused() => LearnAction::Flash(PAUSED_NO_RUN),
            _ => action,
        }
    }

    /// Shows the next kind of run, keeping the selected run while it is one.
    fn next_filter(&mut self) {
        let selected = self.selected_id();
        self.filter = self.filter.next();
        let run = selected
            .and_then(|id| self.runs().iter().position(|run| run.run.id == id))
            .unwrap_or(0);
        self.land(run, selected);
    }

    /// Accepts or rejects the proposal the selected change belongs to.
    fn settle(&self, accept: bool) -> LearnAction {
        match self.selected_edit() {
            Some(StoredEdit {
                run_id,
                op: Some(op),
                proposal: Some(Proposal::Open),
                ..
            }) => match accept {
                true => LearnAction::AcceptOp {
                    run_id: *run_id,
                    op: *op,
                },
                false => LearnAction::RejectOp {
                    run_id: *run_id,
                    op: *op,
                },
            },
            _ => LearnAction::Flash(NOT_PROPOSED),
        }
    }

    fn revert(&self) -> LearnAction {
        match self.selected_edit() {
            None => LearnAction::Flash(NOTHING_SELECTED),
            Some(edit) if edit.proposal == Some(Proposal::Open) => {
                LearnAction::Flash(STILL_PROPOSED)
            }
            Some(edit) if !edit.standing() => LearnAction::Flash(ALREADY_REVERTED),
            Some(StoredEdit {
                run_id,
                op: Some(op),
                ..
            }) => LearnAction::RevertOp {
                run_id: *run_id,
                op: *op,
            },
            Some(edit) => LearnAction::Revert(edit.clone()),
        }
    }

    fn revert_run(&self) -> LearnAction {
        match self.selected_run() {
            None => LearnAction::Flash(NOTHING_SELECTED),
            Some(run) if run.run.kind != DREAM => LearnAction::Flash(NOT_A_DREAM),
            Some(run) if !run.edits.iter().any(StoredEdit::standing) => {
                LearnAction::Flash(RUN_ALREADY_REVERTED)
            }
            Some(run) => LearnAction::RevertRun(run.run.id),
        }
    }

    fn transcript(&self) -> LearnAction {
        self.selected_run().map_or(LearnAction::Consumed, |run| {
            LearnAction::Transcript(run.run.id)
        })
    }

    fn select(&mut self, run: usize) {
        self.land(run, self.selected_id());
    }

    /// Selects run `run`, or the last one past the end. A run other than
    /// `before` starts on its first change, with its detail scrolled to the
    /// top.
    fn land(&mut self, run: usize, before: Option<i64>) {
        self.run = run.min(self.runs().len().saturating_sub(1));
        if self.selected_id() != before {
            self.edit = 0;
            self.detail_scroll.reset();
        }
        self.reveal_run = true;
    }

    fn pick_edit(&mut self, edit: usize) {
        let last = self
            .selected_run()
            .map_or(0, |run| run.edits.len().saturating_sub(1));
        self.edit = edit.min(last);
        self.reveal_edit = true;
    }

    /// Scrolls the pane under `pos`, the detail unless it is the list.
    pub fn scroll_at(&mut self, pos: Position, delta: i32) {
        match self.list_area.contains(pos) {
            true => self.list_scroll.scroll(delta),
            false => self.detail_scroll.scroll(delta),
        }
    }

    /// A click selects the run or change under it, and a click on the
    /// selected run opens its transcript, as `Enter` does. A footer hint
    /// presses its key.
    pub fn handle_mouse(&mut self, event: MouseEvent) -> LearnAction {
        match self.scrollbar.handle(&event) {
            ScrollbarMouse::Ignored => {}
            ScrollbarMouse::Consumed => return LearnAction::Consumed,
            ScrollbarMouse::ScrollTo(top) => {
                self.detail_scroll
                    .scroll_to(u16::try_from(top).unwrap_or(u16::MAX));
                return LearnAction::Consumed;
            }
        }
        let at = Position::new(event.column, event.row);
        self.pointer = Some(at);
        if let Some(key) = self.footer.handle_mouse(event) {
            return self.handle_key(key);
        }
        match event.kind {
            MouseEventKind::ScrollUp => self.scroll_at(at, 1),
            MouseEventKind::ScrollDown => self.scroll_at(at, -1),
            MouseEventKind::Down(MouseButton::Left) => match (self.run_at(at), self.edit_at(at)) {
                (Some(run), _) if run == self.run => return self.transcript(),
                (Some(run), _) => self.select(run),
                (None, Some(edit)) => self.pick_edit(edit),
                (None, None) => {}
            },
            _ => {}
        }
        LearnAction::Consumed
    }

    /// The listed run under `at`, measured against the frame last drawn.
    fn run_at(&self, at: Position) -> Option<usize> {
        if !self.list_area.contains(at) {
            return None;
        }
        let run = usize::from(at.y - self.list_area.y + self.list_scroll.offset());
        (run < self.runs().len()).then_some(run)
    }

    /// The change the detail row under `at` belongs to.
    fn edit_at(&self, at: Position) -> Option<usize> {
        if !self.detail_area.contains(at) {
            return None;
        }
        let row = usize::from(at.y - self.detail_area.y + self.detail_scroll.offset());
        self.detail_edits.get(row).copied().flatten()
    }

    /// Draws at the popup's full height whatever it holds, so moving the
    /// selection never resizes it.
    pub fn view(&mut self, frame: &mut Frame, area: Rect) -> Rect {
        if !self.open {
            return Rect::default();
        }
        grab_scope!("learn_inspector", area);

        let theme = theme::current();
        let modal = Modal {
            title: TITLE,
            width_percent: WIDTH_PERCENT,
            max_height_percent: MAX_HEIGHT_PERCENT,
        };
        let (popup, inner) = modal.render(frame, area, area.height);
        let padded = Rect {
            x: inner.x + H_PAD,
            width: inner.width.saturating_sub(H_PAD * 2),
            ..inner
        };
        let [header, panes, footer] = Layout::vertical([
            Constraint::Length(HEADER_ROWS),
            Constraint::Fill(1),
            Constraint::Length(FOOTER_ROWS),
        ])
        .areas(padded);
        frame.render_widget(
            Paragraph::new(self.header_lines(&theme, Timestamp::now().as_millisecond())),
            header,
        );
        let (list, detail) = PANES.split(panes);
        self.render_list(frame, list, &theme);
        self.render_detail(frame, detail, &theme);
        self.footer.draw(frame, footer, HINTS.to_vec());
        self.popup = popup;
        popup
    }

    fn header_lines(&self, theme: &Theme, now_ms: i64) -> Vec<Line<'static>> {
        let Some(Ok(snapshot)) = &self.snapshot else {
            return Vec::new();
        };
        let (state, style) = match (snapshot.paused(), self.live) {
            (true, _) => (STATE_PAUSED, theme.tool_warning),
            (false, true) => (STATE_ON, theme.tool_success),
            (false, false) => (STATE_OFF_HERE, theme.status_dim),
        };
        let last = snapshot
            .state
            .as_ref()
            .map(|state| state.last_run_ms)
            .filter(|at| *at > 0)
            .map_or_else(
                || NEVER_RUN.to_owned(),
                |at| format!("{LAST_RUN}{}{AGO}", age(now_ms - at)),
            );
        vec![
            Line::from(vec![
                Span::styled(STATE_LABEL, theme.keybind_desc),
                Span::styled(state, style),
                Span::styled(format!("{SEPARATOR}{last}"), theme.status_dim),
            ]),
            Line::from(vec![
                Span::styled(PROJECT_LABEL, theme.keybind_desc),
                Span::styled(escape_terminal_controls(&snapshot.project), theme.tool_path),
            ]),
            Line::from(vec![
                Span::styled(DAY_LABEL, theme.keybind_desc),
                Span::styled(LEARNER_COUNT, kind_style(LEARN_KIND, theme)),
                Span::raw(format!(
                    "{}/{MAX_RUNS_PER_DAY}",
                    snapshot.learner_runs_in_day
                )),
                Span::styled(SEPARATOR, theme.status_dim),
                Span::styled(DREAM_COUNT, kind_style(DREAM_KIND, theme)),
                Span::raw(format!("{}/{MAX_DREAMS_PER_DAY}", snapshot.dreams_in_day)),
                Span::styled(
                    format!("{SEPARATOR}{SHOWING}{}", self.filter.label()),
                    theme.status_dim,
                ),
            ]),
        ]
    }

    /// One row per run. The list scrolls only to keep the selection on
    /// screen, so the rows around it stay put.
    fn render_list(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        self.list_area = area;
        let hovered = self.pointer.and_then(|at| self.run_at(at));
        let runs = self.runs();
        let count = u16::try_from(runs.len()).unwrap_or(u16::MAX);
        let lines: Vec<Line<'static>> = match &self.snapshot {
            None => vec![Line::styled(READING, theme.status_dim)],
            Some(Err(error)) => vec![Line::styled(
                format!("{READ_FAILED}{}", escape_terminal_controls(error)),
                theme.tool_error,
            )],
            Some(Ok(_)) if runs.is_empty() => {
                vec![Line::styled(self.filter.empty(), theme.status_dim)]
            }
            Some(Ok(_)) => runs
                .iter()
                .enumerate()
                .map(|(index, run)| {
                    let line = run_line(run, index == self.run, theme);
                    let hovered = hovered == Some(index);
                    let style = hover_style(line.style, hovered);
                    line.style(style)
                })
                .collect(),
        };
        self.list_scroll.update_dimensions(count, area.height);
        if mem::take(&mut self.reveal_run) {
            self.list_scroll
                .reveal(u16::try_from(self.run).unwrap_or(u16::MAX), 1);
        }
        let offset = self.list_scroll.offset();
        frame.render_widget(Paragraph::new(lines).scroll((offset, 0)), area);
        pointer::mark_rows(
            area,
            offset,
            (0..count).map(|row| (row, 1)),
            PointerShape::Pointer,
        );
    }

    /// The selected run's detail, wrapped to the pane and scrolled on its
    /// own.
    fn render_detail(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        self.detail_area = area;
        let hovered = self.pointer.and_then(|at| self.edit_at(at));
        let mut detail = Detail {
            width: area.width.saturating_sub(SCROLLBAR_COLS).max(1),
            lines: Vec::new(),
            edits: Vec::new(),
        };
        if let Some(run) = self.selected_run() {
            detail_lines(run, self.edit, theme, &mut detail);
        }
        let Detail {
            mut lines, edits, ..
        } = detail;
        for (line, edit) in lines.iter_mut().zip(&edits) {
            if hovered.is_some() && *edit == hovered {
                line.style = hover_style(line.style, true);
            }
        }
        let total = u16::try_from(lines.len()).unwrap_or(u16::MAX);
        self.detail_scroll.update_dimensions(total, area.height);
        if mem::take(&mut self.reveal_edit)
            && let Some(top) = edits.iter().position(|edit| *edit == Some(self.edit))
        {
            let rows = edits
                .iter()
                .filter(|edit| **edit == Some(self.edit))
                .count();
            self.detail_scroll.reveal_and_hold(
                u16::try_from(top).unwrap_or(u16::MAX),
                u16::try_from(rows).unwrap_or(u16::MAX).min(area.height),
            );
        }
        let offset = self.detail_scroll.offset();
        frame.render_widget(Paragraph::new(lines).scroll((offset, 0)), area);
        pointer::mark_rows(
            area,
            offset,
            (0u16..)
                .zip(&edits)
                .filter(|(_, edit)| edit.is_some())
                .map(|(row, _)| (row, 1)),
            PointerShape::Pointer,
        );
        self.scrollbar.draw(frame, area, total, offset);
        self.detail_edits = edits;
    }
}

impl Default for LearnInspector {
    fn default() -> Self {
        Self::new()
    }
}

impl Overlay for LearnInspector {
    fn docs_topic(&self) -> Option<DocsTopic> {
        Some(DocsTopic::Learning)
    }

    fn is_open(&self) -> bool {
        self.open
    }

    fn close(&mut self) {
        self.close();
    }
}

fn age(millis: i64) -> String {
    format_elapsed(u64::try_from(millis.max(0) / MILLIS_PER_SECOND).unwrap_or_default())
}

fn kind_label(run: &LearningRun) -> &'static str {
    match run.kind == DREAM {
        true => DREAM_KIND,
        false => LEARN_KIND,
    }
}

fn kind_style(kind: &str, theme: &Theme) -> Style {
    match kind {
        DREAM_KIND => theme.queue,
        _ => theme.keybind_key,
    }
}

/// What became of a run, in the words its kind calls for.
fn outcome<'a>(run: &'a LearnRun, theme: &Theme) -> (&'a str, Style) {
    let outcome = match (run.run.finished_ms, run.run.outcome.as_str()) {
        (None, _) => RUNNING,
        (Some(_), LEARNED) if run.edits.is_empty() => NO_CHANGES,
        (Some(_), LEARNED) if run.run.kind == DREAM => DREAMED,
        (Some(_), stored) => stored,
    };
    let style = match outcome {
        LEARNED | DREAMED => theme.tool_success,
        PARTIAL | CONFLICT | DEFERRED => theme.tool_warning,
        FAILED => theme.tool_error,
        _ => theme.status_dim,
    };
    (outcome, style)
}

fn run_line(run: &LearnRun, selected: bool, theme: &Theme) -> Line<'static> {
    let (outcome, outcome_style) = outcome(run, theme);
    let kind = kind_label(&run.run);
    let mut spans = vec![
        Span::styled(mark(selected), theme.accent),
        Span::styled(clock(run.run.started_ms), theme.timestamp),
        Span::raw(COLUMN_GAP),
        Span::styled(kind, kind_style(kind, theme)),
        Span::raw(COLUMN_GAP),
    ];
    if run.edits.is_empty() {
        spans.push(Span::styled(
            escape_terminal_controls(outcome),
            outcome_style,
        ));
    } else {
        spans.push(Span::styled(
            format!("{:<OUTCOME_COLS$}", escape_terminal_controls(outcome)),
            outcome_style,
        ));
        spans.push(Span::raw(format!(
            "{COLUMN_GAP}{}",
            edit_counts(&run.edits)
        )));
    }
    let line = Line::from(spans);
    match selected {
        true => line.style(theme.item_selected),
        false => line,
    }
}

/// `project 1 · memory 2 · skill 1`, in the order targets are listed
/// everywhere else, skill drafts last.
fn edit_counts(edits: &[StoredEdit]) -> String {
    LearningTarget::ALL
        .iter()
        .map(|target| target.as_str())
        .chain([SKILL_TARGET])
        .filter_map(|target| {
            let count = edits
                .iter()
                .filter(|edit| edit.edit.target == target)
                .count();
            (count > 0).then(|| format!("{target} {count}"))
        })
        .collect::<Vec<_>>()
        .join(SEPARATOR)
}

/// `proposed 4 · applied 2 · dropped 3 (memory 2, unresolved 1)`, leaving
/// out what is zero. `None` when everything is.
fn count_line(run: &LearnRun) -> Option<String> {
    let RunCounts {
        proposed,
        applied,
        identical,
        conflicted,
        skipped,
        failed,
        awaiting,
        indexed,
    } = run.counts;
    let mut parts: Vec<String> = [
        (PROPOSED, proposed),
        (APPLIED, applied),
        (IDENTICAL, identical),
        (CONFLICTED, conflicted),
        (SCREENED_OUT, skipped),
        (FAILED_OPS, failed),
        (AWAITING, awaiting),
        (INDEXED, indexed),
    ]
    .into_iter()
    .filter(|(_, count)| *count > 0)
    .map(|(label, count)| format!("{label} {count}"))
    .collect();
    let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
    for dropped in &run.dropped {
        *kinds.entry(dropped.target.as_str()).or_default() += 1;
    }
    if !kinds.is_empty() {
        let kinds: Vec<String> = kinds
            .into_iter()
            .map(|(kind, count)| format!("{} {count}", escape_terminal_controls(kind)))
            .collect();
        parts.push(format!(
            "{DROPPED} {} ({})",
            run.dropped.len(),
            kinds.join(KIND_SEPARATOR)
        ));
    }
    (!parts.is_empty()).then(|| parts.join(SEPARATOR))
}

/// The run's kind, when and how it ended, what it cost, its summary and
/// counts, then its changes and the items it dropped.
fn detail_lines(run: &LearnRun, selected: usize, theme: &Theme, detail: &mut Detail) {
    let (outcome, outcome_style) = outcome(run, theme);
    let kind = kind_label(&run.run);
    let title = match kind {
        DREAM_KIND => DREAM_TITLE,
        _ => LEARN_TITLE,
    };
    detail.text(vec![
        Span::styled(title, kind_style(kind, theme).patch(theme.bold)),
        Span::styled(
            format!("{SEPARATOR}{}", clock(run.run.started_ms)),
            theme.timestamp,
        ),
        Span::styled(SEPARATOR, theme.status_dim),
        Span::styled(escape_terminal_controls(outcome), outcome_style),
    ]);
    let cost = cost(&run.run);
    if !cost.is_empty() {
        detail.text(vec![Span::styled(cost, theme.tool_dim)]);
    }
    if !run.run.summary.is_empty() {
        detail.text(vec![Span::styled(
            escape_terminal_controls(&run.run.summary),
            theme.item,
        )]);
    }
    if let Some(counts) = count_line(run) {
        detail.text(vec![Span::styled(counts, theme.status_dim)]);
    }
    if !run.edits.is_empty() {
        detail.section(CHANGES_SECTION, theme);
    }
    for (index, edit) in run.edits.iter().enumerate() {
        detail.push(edit_line(edit, index == selected, theme), Some(index));
        for line in diff_lines(edit, index == selected, theme) {
            detail.push(line, Some(index));
        }
    }
    if !run.dropped.is_empty() {
        detail.section(DROPPED_SECTION, theme);
    }
    for dropped in &run.dropped {
        detail.push(dropped_line(dropped, theme), None);
    }
}

/// `anthropic/claude · ~96k tokens · took 2m`, leaving out what the run did
/// not record.
fn cost(run: &LearningRun) -> String {
    let mut parts = Vec::new();
    if !run.model.is_empty() {
        parts.push(escape_terminal_controls(&run.model));
    }
    if run.tokens > 0 {
        parts.push(token_label(u32::try_from(run.tokens).unwrap_or(u32::MAX)));
    }
    if let Some(finished) = run.finished_ms {
        parts.push(format!("{TOOK}{}", age(finished - run.started_ms)));
    }
    parts.join(SEPARATOR)
}

fn edit_line(edit: &StoredEdit, selected: bool, theme: &Theme) -> Line<'static> {
    let refs =
        serde_json::from_str::<Vec<String>>(&edit.edit.evidence).map_or(0, |refs| refs.len());
    let unit = if refs == 1 { ONE_REF } else { REFS };
    let mut spans = vec![
        Span::styled(mark(selected), theme.accent),
        Span::styled(
            escape_terminal_controls(&edit.edit.target),
            theme.keybind_key,
        ),
        Span::raw(COLUMN_GAP),
        Span::styled(escape_terminal_controls(&edit.edit.path), theme.tool_path),
        Span::styled(format!("{SEPARATOR}{refs}{unit}"), theme.status_dim),
    ];
    if let Some(op) = edit.op {
        spans.push(Span::styled(
            format!("{SEPARATOR}{OP_LABEL}{}", op + 1),
            theme.status_dim,
        ));
    }
    let mark = match edit.proposal {
        Some(Proposal::Open) => Some((PROPOSED_MARK, theme.accent)),
        Some(Proposal::Rejected) => Some((REJECTED_MARK, theme.tool_warning)),
        _ if edit.reverted_ms.is_some() => Some((REVERTED_MARK, theme.tool_warning)),
        _ => None,
    };
    if let Some((text, style)) = mark {
        spans.push(Span::styled(text, style));
    }
    Line::from(spans)
}

fn dropped_line(dropped: &Dropped, theme: &Theme) -> Line<'static> {
    Line::from(vec![
        Span::styled(
            format!(
                "{DROPPED_INDENT}{}: ",
                escape_terminal_controls(&dropped.target)
            ),
            theme.tool_dim,
        ),
        Span::raw(escape_terminal_controls(&dropped.item)),
        Span::styled(
            format!(" ({})", escape_terminal_controls(&dropped.reason)),
            theme.status_dim,
        ),
    ])
}

/// What a change did: the bullets an instruction block or the cue words a
/// note lost and gained, or what became of a note or a skill, with the
/// selected one's lines as a unified diff.
fn diff_lines(edit: &StoredEdit, selected: bool, theme: &Theme) -> Vec<Line<'static>> {
    let (before, after) = (edit.edit.before.as_deref(), edit.edit.after.as_deref());
    let labels = match edit.edit.target.as_str() {
        target if target == LearningTarget::Memory.as_str() => {
            Some([NEW_NOTE, REWROTE_NOTE, REMOVED_NOTE])
        }
        SKILL_TARGET => Some([NEW_SKILL, PATCHED_SKILL, REMOVED_SKILL]),
        _ => None,
    };
    if let Some([new, rewrote, removed]) = labels {
        let (text, style) = match (before, after) {
            (None, _) => (new, theme.diff_new),
            (Some(_), Some(_)) => (rewrote, theme.tool_dim),
            (Some(_), None) => (removed, theme.diff_old),
        };
        let mut lines = vec![Line::styled(format!("{DETAIL_INDENT}{text}"), style)];
        if selected {
            lines.extend(note_diff(
                before.unwrap_or_default(),
                after.unwrap_or_default(),
                theme,
            ));
        }
        return lines;
    }
    if edit.edit.target == VERIFIED_TARGET {
        return vec![Line::styled(
            format!("{DETAIL_INDENT}{VERIFIED_NOTE}"),
            theme.tool_dim,
        )];
    }
    let items = |text: &str| match edit.edit.target == CUES_TARGET {
        true => serde_json::from_str::<Vec<String>>(text).unwrap_or_default(),
        false => bullets(text),
    };
    let before = before.map(items).unwrap_or_default();
    let after = after.map(items).unwrap_or_default();
    let removed = before
        .iter()
        .filter(|item| !after.contains(item))
        .map(|item| (REMOVED, item.as_str(), theme.diff_old));
    let added = after
        .iter()
        .filter(|item| !before.contains(item))
        .map(|item| (ADDED, item.as_str(), theme.diff_new));
    removed
        .chain(added)
        .map(|(sign, item, style)| diff_line(sign, item, style))
        .collect()
}

/// The note's changed lines with their context, a gap between hunks.
fn note_diff(before: &str, after: &str, theme: &Theme) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for (index, hunk) in compute_hunks(before, after).into_iter().enumerate() {
        if index > 0 {
            lines.push(diff_line(UNCHANGED, HUNK_GAP, theme.status_dim));
        }
        for line in hunk.lines {
            match line {
                DiffLine::Unchanged(text) => {
                    lines.push(diff_line(UNCHANGED, &text, theme.tool_dim));
                }
                DiffLine::Reindented { before, after } => {
                    lines.push(diff_line(REMOVED, &span_text(&before), theme.diff_old));
                    lines.push(diff_line(ADDED, &span_text(&after), theme.diff_new));
                }
                DiffLine::Removed(spans) => {
                    lines.push(diff_line(REMOVED, &span_text(&spans), theme.diff_old));
                }
                DiffLine::Added(spans) => {
                    lines.push(diff_line(ADDED, &span_text(&spans), theme.diff_new));
                }
            }
        }
    }
    lines
}

/// The sign is the line's first span, so a long line wraps under its text.
fn diff_line(sign: &str, text: &str, style: Style) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{DETAIL_INDENT}{sign}"), style),
        Span::styled(escape_terminal_controls(text), style),
    ])
}

fn mark(selected: bool) -> &'static str {
    if selected {
        SELECTED_MARK
    } else {
        UNSELECTED_MARK
    }
}

fn clock(at: i64) -> String {
    Timestamp::from_millisecond(at)
        .map(|at| {
            at.to_zoned_datetime(TimeZone::system())
                .strftime(RUN_TIME_FORMAT)
                .to_string()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use caudra_agent::learning::targets::{BLOCK_CLOSE, BLOCK_OPEN};
    use caudra_storage::learning::{LEARN, LearningEdit};
    use crossterm::event::KeyModifiers;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use ratatui::style::Modifier;
    use test_case::test_case;

    use super::{
        ADDED, ALREADY_REVERTED, DETAIL_INDENT, DREAM_KIND, DREAMED, DROPPED_INDENT, Detail,
        Dropped, H_PAD, HINTS, KeyCode, KeyEvent, LEARN_KIND, LEARNED, LearnAction, LearnInspector,
        LearnRun, LearnSnapshot, LearningProject, LearningRun, LearningTarget, Line, Modal,
        MouseButton, MouseEvent, MouseEventKind, NEW_NOTE, NO_CHANGES, NO_DREAMS, NO_RUNS,
        NOTHING_SELECTED, PAUSED_NO_RUN, Position, REMOVED, REWROTE_NOTE, Rect, RunCounts,
        StoredEdit, WIDTH_PERCENT, count_line, diff_lines, dropped_line, run_line, theme,
    };
    use super::{
        CUES_TARGET, DREAM, NEW_SKILL, NOT_A_DREAM, NOT_PROPOSED, Proposal, RUN_ALREADY_REVERTED,
        SKILL_TARGET, STILL_PROPOSED, UNCHANGED,
    };
    use crate::components::hint_hits;

    const RUN_ID: i64 = 7;
    const PROJECT: &str = "/repo";
    const AGENTS: &str = "/repo/AGENTS.md";
    const NOTE: &str = "build.md";
    const KEPT: &str = "Use make check";
    const GAINED: &str = "Run nextest per crate";
    const LOST: &str = "Prefer cargo test";
    const REVERTED_AT: i64 = 5;
    const SCREEN_WIDTH: u16 = 100;
    const SCREEN_HEIGHT: u16 = 40;
    const WIDE: (u16, u16) = (160, 45);
    const NARROW: (u16, u16) = (90, 40);
    const TRANSCRIPT_HINT: usize = 0;
    const FILTER_HINT: usize = 3;
    const CLOSE_HINT: usize = 6;
    const NARROW_TERMINAL: u16 = 80;
    const NOT_DRAWN: &str = "the row was drawn";
    const LISTED_RUNS: i64 = 6;
    const MINUTE_MS: i64 = 60_000;
    const LONG_LINE: &str =
        "a long line that the detail pane cannot hold on one row, so it wraps under its own text";
    const TOO_LONG_REASON: &str = "too long";
    const NO_EVIDENCE_REASON: &str = "cites no history";
    const MEMORY: &str = "memory";
    const UNRESOLVED: &str = "unresolved";

    fn block(bullets: &[&str]) -> String {
        let body: String = bullets
            .iter()
            .map(|bullet| format!("- {bullet}\n"))
            .collect();
        format!("# Notes\n\n{BLOCK_OPEN}\n## Learned\n\n{body}{BLOCK_CLOSE}\n")
    }

    fn edit(seq: i64, target: LearningTarget, before: Option<String>, after: &str) -> StoredEdit {
        StoredEdit {
            run_id: RUN_ID,
            seq,
            edit: LearningEdit {
                target: target.as_str().to_owned(),
                path: match target {
                    LearningTarget::Memory => NOTE.to_owned(),
                    _ => AGENTS.to_owned(),
                },
                before,
                after: Some(after.to_owned()),
                evidence: r#"["s1#1","s2#4"]"#.to_owned(),
            },
            reverted_ms: None,
            op: None,
            proposal: None,
        }
    }

    fn run(edits: Vec<StoredEdit>) -> LearnRun {
        LearnRun {
            run: LearningRun {
                id: RUN_ID,
                started_ms: 0,
                finished_ms: Some(1),
                from_ms: 0,
                through_ms: 1,
                outcome: LEARNED.to_owned(),
                model: String::new(),
                tokens: 0,
                summary: String::new(),
                dropped: "[]".to_owned(),
                counts: "{}".to_owned(),
                contradicted: "[]".to_owned(),
                kind: LEARN.to_owned(),
            },
            edits,
            dropped: Vec::new(),
            counts: RunCounts::default(),
        }
    }

    fn inspector(runs: Vec<LearnRun>) -> LearnInspector {
        let mut inspector = LearnInspector::new();
        inspector.open(true);
        inspector.fill(
            Ok(LearnSnapshot {
                project: PROJECT.to_owned(),
                state: None,
                runs,
                ..LearnSnapshot::default()
            }),
            true,
        );
        inspector
    }

    fn text(lines: &[Line<'_>]) -> String {
        lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn press(inspector: &mut LearnInspector, code: KeyCode) -> LearnAction {
        inspector.handle_key(KeyEvent::from(code))
    }

    #[test]
    fn a_run_row_counts_its_changes_per_target() {
        let edits = vec![
            edit(0, LearningTarget::Project, None, &block(&[GAINED])),
            edit(1, LearningTarget::Memory, None, KEPT),
            edit(2, LearningTarget::Memory, Some(KEPT.to_owned()), GAINED),
        ];
        let row = text(&[run_line(&run(edits), false, &theme::current())]);
        assert!(row.ends_with("project 1 \u{b7} memory 2"), "{row}");
        let empty = text(&[run_line(&run(Vec::new()), false, &theme::current())]);
        assert!(empty.ends_with(NO_CHANGES), "{empty}");
    }

    #[test_case(RunCounts::default(), &[], None ; "nothing_to_count")]
    #[test_case(
        RunCounts { proposed: 3, applied: 1, skipped: 4, ..RunCounts::default() },
        &[(MEMORY, TOO_LONG_REASON), (UNRESOLVED, NO_EVIDENCE_REASON), (MEMORY, NO_EVIDENCE_REASON)],
        Some("proposed 3 \u{b7} applied 1 \u{b7} screened out 4 \u{b7} dropped 3 (memory 2, unresolved 1)") ;
        "what_became_of_each_item"
    )]
    fn a_run_counts_what_became_of_its_items(
        counts: RunCounts,
        dropped: &[(&str, &str)],
        expected: Option<&str>,
    ) {
        let mut counted = run(Vec::new());
        counted.counts = counts;
        counted.dropped = dropped
            .iter()
            .map(|(target, reason)| Dropped {
                target: (*target).to_owned(),
                item: NOTE.to_owned(),
                reason: (*reason).to_owned(),
            })
            .collect();
        assert_eq!(count_line(&counted).as_deref(), expected);
    }

    #[test]
    fn an_instruction_change_shows_only_the_bullets_it_moved() {
        let changed = edit(
            0,
            LearningTarget::Project,
            Some(block(&[KEPT, LOST])),
            &block(&[KEPT, GAINED]),
        );
        let shown = text(&diff_lines(&changed, false, &theme::current()));
        assert_eq!(
            shown,
            format!("{DETAIL_INDENT}{REMOVED}{LOST}\n{DETAIL_INDENT}{ADDED}{GAINED}")
        );
    }

    #[test_case(None, NEW_NOTE; "created")]
    #[test_case(Some(KEPT), REWROTE_NOTE; "rewritten")]
    fn a_note_change_says_what_became_of_the_note(before: Option<&str>, expected: &str) {
        let changed = edit(0, LearningTarget::Memory, before.map(str::to_owned), GAINED);
        let shown = text(&diff_lines(&changed, false, &theme::current()));
        assert_eq!(shown, format!("{DETAIL_INDENT}{expected}"));
    }

    /// A skill draft reads as a new skill, shows its whole file once
    /// selected, and counts beside the run's other changes.
    #[test]
    fn a_skill_draft_shows_its_file() {
        let mut drafted = edit(0, LearningTarget::Memory, None, GAINED);
        drafted.edit.target = SKILL_TARGET.to_owned();

        let shown = text(&diff_lines(&drafted, true, &theme::current()));
        let row = text(&[run_line(&run(vec![drafted]), false, &theme::current())]);

        assert_eq!(
            shown,
            format!("{DETAIL_INDENT}{NEW_SKILL}\n{DETAIL_INDENT}{ADDED}{GAINED}")
        );
        assert!(row.ends_with(&format!("{SKILL_TARGET} 1")), "{row}");
    }

    #[test]
    fn revert_asks_for_the_selected_change_once() {
        let mut first = edit(0, LearningTarget::Memory, None, KEPT);
        first.reverted_ms = Some(REVERTED_AT);
        let second = edit(1, LearningTarget::Memory, None, GAINED);
        let mut inspector = inspector(vec![run(vec![first, second.clone()])]);

        assert_eq!(
            press(&mut inspector, KeyCode::Char('u')),
            LearnAction::Flash(ALREADY_REVERTED)
        );
        press(&mut inspector, KeyCode::Right);
        assert_eq!(
            press(&mut inspector, KeyCode::Char('u')),
            LearnAction::Revert(second)
        );
    }

    #[test]
    fn the_selected_note_change_shows_a_unified_diff() {
        let before = format!("{KEPT}\n{LOST}\n");
        let after = format!("{KEPT}\n{GAINED}\n");
        let changed = edit(0, LearningTarget::Memory, Some(before), &after);
        let shown = text(&diff_lines(&changed, true, &theme::current()));
        assert_eq!(
            shown,
            [
                format!("{DETAIL_INDENT}{REWROTE_NOTE}"),
                format!("{DETAIL_INDENT}{UNCHANGED}{KEPT}"),
                format!("{DETAIL_INDENT}{REMOVED}{LOST}"),
                format!("{DETAIL_INDENT}{ADDED}{GAINED}"),
            ]
            .join("\n")
        );
    }

    #[test]
    fn a_cue_change_shows_the_words_it_moved() {
        let mut changed = edit(
            0,
            LearningTarget::Memory,
            Some(json(&[KEPT, LOST])),
            &json(&[KEPT, GAINED]),
        );
        changed.edit.target = CUES_TARGET.to_owned();
        let shown = text(&diff_lines(&changed, true, &theme::current()));
        assert_eq!(
            shown,
            format!("{DETAIL_INDENT}{REMOVED}{LOST}\n{DETAIL_INDENT}{ADDED}{GAINED}")
        );
    }

    fn json(words: &[&str]) -> String {
        serde_json::to_string(words).expect("cue words")
    }

    fn dream(edits: Vec<StoredEdit>) -> LearnRun {
        let mut dreamt = run(edits
            .into_iter()
            .map(|edit| StoredEdit {
                op: Some(edit.seq),
                ..edit
            })
            .collect());
        dreamt.run.kind = DREAM.to_owned();
        dreamt
    }

    #[test_case(dream(vec![edit(0, LearningTarget::Memory, None, KEPT)]), KeyCode::Char('u') => LearnAction::RevertOp { run_id: RUN_ID, op: 0 }; "a_dream_change_reverts_its_operation")]
    #[test_case(dream(vec![edit(0, LearningTarget::Memory, None, KEPT)]), KeyCode::Char('U') => LearnAction::RevertRun(RUN_ID); "a_dream_reverts_whole")]
    #[test_case(run(vec![edit(0, LearningTarget::Memory, None, KEPT)]), KeyCode::Char('U') => LearnAction::Flash(NOT_A_DREAM); "a_learning_run_does_not_revert_whole")]
    #[test_case(dream(Vec::new()), KeyCode::Char('U') => LearnAction::Flash(RUN_ALREADY_REVERTED); "a_dream_with_nothing_left_says_so")]
    fn a_dream_reverts_by_operation_or_whole(run: LearnRun, key: KeyCode) -> LearnAction {
        press(&mut inspector(vec![run]), key)
    }

    fn proposed(proposal: Proposal) -> LearnRun {
        dream(vec![StoredEdit {
            proposal: Some(proposal),
            ..edit(0, LearningTarget::Memory, None, KEPT)
        }])
    }

    #[test_case(proposed(Proposal::Open), KeyCode::Char('a') => LearnAction::AcceptOp { run_id: RUN_ID, op: 0 }; "accept")]
    #[test_case(proposed(Proposal::Open), KeyCode::Char('x') => LearnAction::RejectOp { run_id: RUN_ID, op: 0 }; "reject")]
    #[test_case(proposed(Proposal::Open), KeyCode::Char('u') => LearnAction::Flash(STILL_PROPOSED); "a_proposal_is_not_reverted")]
    #[test_case(proposed(Proposal::Open), KeyCode::Char('U') => LearnAction::Flash(RUN_ALREADY_REVERTED); "a_run_of_proposals_has_nothing_to_revert")]
    #[test_case(proposed(Proposal::Rejected), KeyCode::Char('a') => LearnAction::Flash(NOT_PROPOSED); "a_rejected_proposal_stays_rejected")]
    #[test_case(proposed(Proposal::Accepted), KeyCode::Char('u') => LearnAction::RevertOp { run_id: RUN_ID, op: 0 }; "an_accepted_proposal_reverts")]
    fn a_proposal_is_accepted_or_rejected(run: LearnRun, key: KeyCode) -> LearnAction {
        press(&mut inspector(vec![run]), key)
    }

    #[test]
    fn revert_without_changes_says_so() {
        let mut inspector = inspector(vec![run(Vec::new())]);
        assert_eq!(
            press(&mut inspector, KeyCode::Char('u')),
            LearnAction::Flash(NOTHING_SELECTED)
        );
    }

    #[test_case(false => LearnAction::SetPaused(true); "running_pauses")]
    #[test_case(true => LearnAction::SetPaused(false); "paused_resumes")]
    fn pause_toggles_the_stored_state(paused: bool) -> LearnAction {
        press(&mut inspector_paused(paused), KeyCode::Char('p'))
    }

    #[test_case(false, 'n' => LearnAction::RunNow; "running_runs")]
    #[test_case(true, 'n' => LearnAction::Flash(PAUSED_NO_RUN); "paused_says_so")]
    #[test_case(false, 'd' => LearnAction::DreamNow; "running_dreams")]
    #[test_case(true, 'd' => LearnAction::Flash(PAUSED_NO_RUN); "paused_refuses_a_dream")]
    fn run_and_dream_now_respect_a_pause(paused: bool, key: char) -> LearnAction {
        press(&mut inspector_paused(paused), KeyCode::Char(key))
    }

    fn inspector_paused(paused: bool) -> LearnInspector {
        let mut inspector = inspector(Vec::new());
        if let Some(Ok(snapshot)) = &mut inspector.snapshot {
            snapshot.state = Some(LearningProject {
                paused,
                ..LearningProject::default()
            });
        }
        inspector
    }

    #[test]
    fn a_reread_keeps_the_selected_run() {
        let older = run(Vec::new());
        let mut newer = run(Vec::new());
        newer.run.id = RUN_ID + 1;
        let mut inspector = inspector(vec![newer.clone(), older.clone()]);
        press(&mut inspector, KeyCode::Down);
        let mut newest = run(Vec::new());
        newest.run.id = RUN_ID + 2;
        inspector.fill(
            Ok(LearnSnapshot {
                project: PROJECT.to_owned(),
                state: None,
                runs: vec![newest, newer, older],
                ..LearnSnapshot::default()
            }),
            true,
        );
        assert_eq!(inspector.selected_run().map(|run| run.run.id), Some(RUN_ID));
    }

    #[test]
    fn the_newest_selected_follows_a_run_that_starts() {
        let older = run(Vec::new());
        let mut inspector = inspector(vec![older.clone()]);
        let mut started = run(Vec::new());
        started.run.id = RUN_ID + 1;
        inspector.fill(
            Ok(LearnSnapshot {
                project: PROJECT.to_owned(),
                state: None,
                runs: vec![started, older],
                ..LearnSnapshot::default()
            }),
            true,
        );
        assert_eq!(
            press(&mut inspector, KeyCode::Char('t')),
            LearnAction::Transcript(RUN_ID + 1)
        );
    }

    #[test]
    fn a_run_that_starts_opens_on_its_first_change() {
        let edits = vec![
            edit(0, LearningTarget::Memory, None, KEPT),
            edit(1, LearningTarget::Memory, None, GAINED),
        ];
        let mut inspector = inspector(vec![run(edits.clone())]);
        press(&mut inspector, KeyCode::Right);
        let mut started = run(edits.clone());
        started.run.id = RUN_ID + 1;
        inspector.fill(
            Ok(LearnSnapshot {
                project: PROJECT.to_owned(),
                state: None,
                runs: vec![started, run(edits)],
                ..LearnSnapshot::default()
            }),
            true,
        );
        assert_eq!(inspector.edit, 0);
    }

    #[test]
    fn a_reread_of_the_same_runs_keeps_the_selected_change() {
        let edits = vec![
            edit(0, LearningTarget::Memory, None, KEPT),
            edit(1, LearningTarget::Memory, None, GAINED),
        ];
        let mut inspector = inspector(vec![run(edits.clone())]);
        press(&mut inspector, KeyCode::Right);
        inspector.fill(
            Ok(LearnSnapshot {
                project: PROJECT.to_owned(),
                state: None,
                runs: vec![run(edits.clone())],
                ..LearnSnapshot::default()
            }),
            true,
        );
        assert_eq!(inspector.selected_edit(), edits.get(1));
    }

    #[test_case(LEARN, LEARN_KIND ; "a_learner_run")]
    #[test_case(DREAM, DREAM_KIND ; "a_dream")]
    fn a_row_names_its_kind(kind: &str, label: &str) {
        let mut listed = run(Vec::new());
        listed.run.kind = kind.to_owned();
        let row = text(&[run_line(&listed, false, &theme::current())]);
        assert!(row.contains(&format!("  {label}  ")), "{row}");
    }

    #[test_case(LEARN, true => LEARNED.to_owned() ; "a_learner_run_that_changed_notes")]
    #[test_case(DREAM, true => DREAMED.to_owned() ; "a_dream_that_changed_notes")]
    #[test_case(DREAM, false => NO_CHANGES.to_owned() ; "a_dream_that_changed_nothing")]
    fn a_row_says_what_became_of_its_run(kind: &str, changed: bool) -> String {
        let edits = match changed {
            true => vec![edit(0, LearningTarget::Memory, None, KEPT)],
            false => Vec::new(),
        };
        let mut listed = run(edits);
        listed.run.kind = kind.to_owned();
        let (outcome, _) = super::outcome(&listed, &theme::current());
        outcome.to_owned()
    }

    #[test]
    fn a_dropped_item_wraps_under_its_text() {
        let dropped = Dropped {
            target: UNRESOLVED.to_owned(),
            item: NOTE.to_owned(),
            reason: LONG_LINE.to_owned(),
        };
        let mut detail = Detail {
            width: 40,
            lines: Vec::new(),
            edits: Vec::new(),
        };
        detail.push(dropped_line(&dropped, &theme::current()), None);
        let hang = " ".repeat(format!("{DROPPED_INDENT}{UNRESOLVED}: ").len());
        assert!(detail.lines.len() > 1);
        for row in &detail.lines[1..] {
            let row = text(std::slice::from_ref(row));
            assert!(
                row.starts_with(&hang) && !row[hang.len()..].starts_with(' '),
                "{row}"
            );
        }
    }

    #[test]
    fn a_long_diff_line_wraps_under_its_text() {
        let changed = edit(0, LearningTarget::Memory, Some(KEPT.to_owned()), LONG_LINE);
        let mut detail = Detail {
            width: 40,
            lines: Vec::new(),
            edits: Vec::new(),
        };
        for line in diff_lines(&changed, true, &theme::current()) {
            detail.push(line, Some(0));
        }
        let hang = " ".repeat(format!("{DETAIL_INDENT}{ADDED}").len());
        let rows: Vec<String> = detail
            .lines
            .iter()
            .map(|row| text(std::slice::from_ref(row)))
            .collect();
        let added = rows
            .iter()
            .position(|row| row.starts_with(&format!("{DETAIL_INDENT}{ADDED}")))
            .expect(NOT_DRAWN);
        assert!(rows.iter().all(|row| row.chars().count() <= 40), "{rows:?}");
        assert!(rows[added + 1].starts_with(&hang), "{rows:?}");
    }

    #[test]
    fn no_runs_says_so() {
        let mut inspector = inspector(Vec::new());
        assert!(screen(&draw(&mut inspector)).contains(NO_RUNS));
    }

    fn draw(inspector: &mut LearnInspector) -> Buffer {
        draw_at(inspector, (SCREEN_WIDTH, SCREEN_HEIGHT))
    }

    fn draw_at(inspector: &mut LearnInspector, (width, height): (u16, u16)) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                inspector.view(frame, frame.area());
            })
            .unwrap();
        terminal.backend().buffer().clone()
    }

    fn screen(buffer: &Buffer) -> String {
        (0..buffer.area.height)
            .map(|y| row_text(buffer, Rect::new(0, y, buffer.area.width, 1)))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn row_text(buffer: &Buffer, row: Rect) -> String {
        (row.x..row.right())
            .map(|x| buffer[(x, row.y)].symbol())
            .collect()
    }

    /// The text of each list row, without the selection mark.
    fn list_rows(inspector: &LearnInspector, buffer: &Buffer) -> Vec<String> {
        let list = inspector.list_area;
        (list.y..list.bottom())
            .map(|y| {
                row_text(
                    buffer,
                    Rect::new(list.x + 2, y, list.width.saturating_sub(2), 1),
                )
            })
            .collect()
    }

    fn mouse(kind: MouseEventKind, at: Position) -> MouseEvent {
        MouseEvent {
            kind,
            column: at.x,
            row: at.y,
            modifiers: KeyModifiers::NONE,
        }
    }

    /// A press and its release, answering whichever of the two acted.
    fn click(inspector: &mut LearnInspector, at: Position) -> LearnAction {
        let pressed = inspector.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), at));
        let released = inspector.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), at));
        match pressed {
            LearnAction::Consumed => released,
            acted => acted,
        }
    }

    fn row_of_run(inspector: &LearnInspector, run: usize) -> Position {
        let row = u16::try_from(run).unwrap() - inspector.list_scroll.offset();
        Position::new(inspector.list_area.x, inspector.list_area.y + row)
    }

    fn row_of_edit(inspector: &LearnInspector, edit: usize) -> Position {
        let row = inspector
            .detail_edits
            .iter()
            .position(|at| *at == Some(edit))
            .expect(NOT_DRAWN);
        let row = u16::try_from(row).unwrap() - inspector.detail_scroll.offset();
        Position::new(inspector.detail_area.x, inspector.detail_area.y + row)
    }

    fn footer_of(inspector: &LearnInspector) -> Rect {
        let popup = inspector.popup;
        Rect::new(
            popup.x + 1 + H_PAD,
            popup.bottom() - 2,
            popup.width - 2 - H_PAD * 2,
            1,
        )
    }

    fn two_runs() -> LearnInspector {
        let older = run(Vec::new());
        let mut newer = run(Vec::new());
        newer.run.id = RUN_ID + 1;
        inspector(vec![newer, older])
    }

    /// Runs a minute apart, newest first, every other one a dream, each with
    /// a note change whose diff makes its detail longer than the last.
    fn listed_runs() -> LearnInspector {
        let runs = (0..LISTED_RUNS)
            .rev()
            .map(|at| {
                let body = (0..=at)
                    .map(|line| format!("{GAINED} {line}\n"))
                    .collect::<String>();
                let mut listed = run(vec![edit(
                    0,
                    LearningTarget::Memory,
                    Some(KEPT.to_owned()),
                    &body,
                )]);
                listed.run.id = RUN_ID + at;
                listed.run.started_ms = at * MINUTE_MS;
                if at % 2 == 1 {
                    listed.run.kind = DREAM.to_owned();
                }
                listed
            })
            .collect();
        inspector(runs)
    }

    #[test_case(WIDE, &[KeyCode::Down] ; "wide_down")]
    #[test_case(WIDE, &[KeyCode::Down, KeyCode::Down, KeyCode::Up] ; "wide_down_twice_and_up")]
    #[test_case(NARROW, &[KeyCode::Down] ; "narrow_down")]
    #[test_case(NARROW, &[KeyCode::Down, KeyCode::Down, KeyCode::Down] ; "narrow_down_three_times")]
    fn moving_the_selection_leaves_the_rows_in_place(size: (u16, u16), keys: &[KeyCode]) {
        let mut inspector = listed_runs();
        let before = draw_at(&mut inspector, size);
        let rows = list_rows(&inspector, &before);
        let popup = inspector.popup;

        for key in keys {
            press(&mut inspector, *key);
        }
        let after = draw_at(&mut inspector, size);

        assert_ne!(inspector.run, 0);
        assert_eq!(list_rows(&inspector, &after), rows);
        assert_eq!(inspector.popup, popup);
    }

    #[test_case(WIDE ; "wide")]
    #[test_case(NARROW ; "narrow")]
    fn the_popup_keeps_its_size_across_selections(size: (u16, u16)) {
        let mut inspector = listed_runs();
        let mut popups = Vec::new();
        for _ in 0..LISTED_RUNS {
            draw_at(&mut inspector, size);
            popups.push(inspector.popup);
            press(&mut inspector, KeyCode::Down);
        }
        let mut empty = LearnInspector::new();
        empty.open(true);
        draw_at(&mut empty, size);
        popups.push(empty.popup);

        assert!(popups.iter().all(|popup| *popup == popups[0]), "{popups:?}");
    }

    #[test_case(WIDE, false ; "wide_side_by_side")]
    #[test_case(NARROW, true ; "narrow_stacked")]
    fn the_detail_sits_beside_the_list_or_under_it(size: (u16, u16), stacked: bool) {
        let mut inspector = listed_runs();
        draw_at(&mut inspector, size);
        let (list, detail) = (inspector.list_area, inspector.detail_area);
        assert_eq!(detail.y > list.bottom() - 1, stacked);
        assert_eq!(detail.x > list.right() - 1, !stacked);
    }

    #[test_case(0, &[LEARN_KIND, DREAM_KIND] ; "all")]
    #[test_case(1, &[LEARN_KIND] ; "learner_runs")]
    #[test_case(2, &[DREAM_KIND] ; "dreams")]
    fn the_filter_shows_one_kind(presses: usize, shown: &[&str]) {
        let mut inspector = listed_runs();
        for _ in 0..presses {
            press(&mut inspector, KeyCode::Char('f'));
        }
        let buffer = draw(&mut inspector);
        let rows = list_rows(&inspector, &buffer);
        for kind in [LEARN_KIND, DREAM_KIND] {
            let listed = rows.iter().any(|row| row.contains(&format!("  {kind}  ")));
            assert_eq!(listed, shown.contains(&kind), "{kind}: {rows:?}");
        }
    }

    #[test]
    fn the_filter_keeps_the_selected_run_while_it_shows() {
        let mut inspector = listed_runs();
        press(&mut inspector, KeyCode::Down);
        let learner_run = inspector.selected_id();
        press(&mut inspector, KeyCode::Char('f'));
        assert_eq!(inspector.selected_id(), learner_run);
        press(&mut inspector, KeyCode::Char('f'));
        assert_ne!(inspector.selected_id(), learner_run);
    }

    #[test]
    fn a_filter_with_nothing_to_show_says_so() {
        let mut inspector = two_runs();
        press(&mut inspector, KeyCode::Char('f'));
        press(&mut inspector, KeyCode::Char('f'));
        assert!(screen(&draw(&mut inspector)).contains(NO_DREAMS));
    }

    #[test_case(true ; "the_list")]
    #[test_case(false ; "the_detail")]
    fn the_wheel_scrolls_the_pane_under_it(over_list: bool) {
        let mut inspector = listed_runs();
        draw_at(&mut inspector, (SCREEN_WIDTH, 14));
        let pane = match over_list {
            true => inspector.list_area,
            false => inspector.detail_area,
        };
        inspector.handle_mouse(mouse(MouseEventKind::ScrollDown, pane.as_position()));
        assert_eq!(inspector.list_scroll.offset() > 0, over_list);
        assert_eq!(inspector.detail_scroll.offset() > 0, !over_list);
    }

    #[test]
    fn a_click_selects_a_run_and_a_second_opens_its_transcript() {
        let mut inspector = two_runs();
        draw(&mut inspector);
        let older = row_of_run(&inspector, 1);

        assert_eq!(click(&mut inspector, older), LearnAction::Consumed);
        assert_eq!(inspector.selected_run().map(|run| run.run.id), Some(RUN_ID));
        draw(&mut inspector);
        let older = row_of_run(&inspector, 1);
        assert_eq!(
            click(&mut inspector, older),
            LearnAction::Transcript(RUN_ID)
        );
    }

    #[test]
    fn a_click_on_a_change_or_what_it_did_selects_it() {
        let edits = vec![
            edit(0, LearningTarget::Memory, None, KEPT),
            edit(1, LearningTarget::Memory, None, GAINED),
        ];
        let mut inspector = inspector(vec![run(edits.clone())]);
        draw(&mut inspector);
        let change = row_of_edit(&inspector, 1);
        let diff = Position::new(change.x, change.y + 1);

        click(&mut inspector, diff);
        assert_eq!(inspector.selected_edit(), edits.get(1));
    }

    #[test]
    fn the_row_under_the_pointer_is_marked() {
        let mut inspector = two_runs();
        draw(&mut inspector);
        let (newer, older) = (row_of_run(&inspector, 0), row_of_run(&inspector, 1));
        inspector.handle_mouse(mouse(MouseEventKind::Moved, older));
        let buffer = draw(&mut inspector);

        let reversed = |at: Position| buffer[at].modifier.contains(Modifier::REVERSED);
        assert!(reversed(older));
        assert!(!reversed(newer));
    }

    #[test_case(TRANSCRIPT_HINT => LearnAction::Transcript(RUN_ID + 1); "transcript")]
    #[test_case(FILTER_HINT => LearnAction::Consumed; "filter")]
    #[test_case(CLOSE_HINT => LearnAction::Close; "close")]
    fn a_footer_hint_presses_its_key(hint: usize) -> LearnAction {
        let mut inspector = two_runs();
        draw(&mut inspector);
        let hit = hint_hits(HINTS, footer_of(&inspector))[hint];
        click(&mut inspector, hit.as_position())
    }

    #[test]
    fn every_hint_fits_the_narrowest_modal() {
        let width = Modal::inner_width(NARROW_TERMINAL, WIDTH_PERCENT).saturating_sub(H_PAD * 2);
        let footer = Rect::new(0, 0, width, 1);
        assert_eq!(hint_hits(HINTS, footer).len(), HINTS.len());
    }
}
