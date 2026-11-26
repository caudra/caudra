//! `/learn`: the project's learning runs, newest first, with the selected
//! run opened under its row to show what it changed and what it dropped.
//! Reads and writes go through the app, which answers on a later tick.

use std::collections::BTreeMap;
use std::mem;
use std::ops::Range;

use caudra_agent::learning::apply::{Dropped, RunCounts};
use caudra_agent::learning::dream::report::{CUES_TARGET, VERIFIED_TARGET};
use caudra_agent::learning::pump::{CONFLICT, FAILED, LEARNED, PARTIAL};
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
use ratatui::layout::{Position, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

use crate::components::docs_link::DocsTopic;
use crate::components::modal::{CHROME_LINES, Modal};
use crate::components::scrollbar::{Scrollbar, ScrollbarMouse};
use crate::components::{
    Hint, HintBar, ModalScroll, Overlay, escape_terminal_controls, format_elapsed, hover_style,
    visual_rows,
};
use crate::pointer;
use crate::theme::{self, Theme};

const TITLE: &str = " Learning ";
const WIDTH_PERCENT: u16 = 80;
const MAX_HEIGHT_PERCENT: u16 = 82;
const FOOTER_ROWS: u16 = 1;
const H_PAD: u16 = 1;
const MILLIS_PER_SECOND: i64 = 1_000;
const RUN_TIME_FORMAT: &str = "%m-%d %H:%M";
const SELECTED_MARK: &str = "\u{25b8} ";
const UNSELECTED_MARK: &str = "  ";
const EDIT_INDENT: &str = "    ";
const DETAIL_INDENT: &str = "      ";
const SEPARATOR: &str = " \u{b7} ";
const STATE_LABEL: &str = "Learning  ";
const PROJECT_LABEL: &str = "Project   ";
const STATE_ON: &str = "on";
const STATE_PAUSED: &str = "paused";
const STATE_OFF_HERE: &str = "off in this session";
const LAST_RUN: &str = "last run ";
const AGO: &str = " ago";
const NEVER_RUN: &str = "never run";
const RUNNING: &str = "running";
const READING: &str = "Reading learning runs\u{2026}";
const READ_FAILED: &str = "Could not read learning runs: ";
pub(crate) const NO_RUNS: &str = "No learning runs yet.";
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
const REASON_SEPARATOR: &str = ", ";
pub(crate) const NOTHING_SELECTED: &str = "This run changed nothing to revert";
pub(crate) const ALREADY_REVERTED: &str = "That change is already reverted";
pub(crate) const RUN_ALREADY_REVERTED: &str = "Everything this run changed is already reverted";
pub(crate) const NOT_A_DREAM: &str = "Only a dream run reverts whole; u reverts one change";
pub(crate) const NOT_PROPOSED: &str = "Only a proposed change is accepted or rejected";
pub(crate) const STILL_PROPOSED: &str = "That change is only proposed: a accepts it, x rejects it";
pub(crate) const PAUSED_NO_RUN: &str = "Learning is paused for this project; press p to resume";
const REVERT_TIP: &str = "Reverts the selected change, or the whole dream operation it belongs to. U reverts a whole dream run. On a proposed change, a accepts it and x rejects it";
/// Fits the narrowest modal, so `Esc` is never the hint that is dropped.
const HINTS: &[Hint] = &[
    Hint::char("t", "transcript"),
    Hint::char("n", "run now"),
    Hint::char("d", "dream"),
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

/// What a line of the modal answers the pointer for: a run's row, or one of
/// the selected run's changes with the lines that show what it did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowTarget {
    Run(usize),
    Edit(usize),
}

/// The modal's lines, each with the row it belongs to.
#[derive(Default)]
struct Body {
    lines: Vec<Line<'static>>,
    targets: Vec<Option<RowTarget>>,
}

impl Body {
    fn push(&mut self, line: Line<'static>, target: Option<RowTarget>) {
        self.lines.push(line);
        self.targets.push(target);
    }

    /// The line the selection is on: the selected change, else its run.
    fn focus(&self, run: usize, edit: usize) -> Option<usize> {
        let line_of = |target| self.targets.iter().position(|at| *at == Some(target));
        line_of(RowTarget::Edit(edit)).or_else(|| line_of(RowTarget::Run(run)))
    }
}

pub(crate) struct LearnInspector {
    open: bool,
    /// A learner runs for the session in front.
    live: bool,
    snapshot: Option<Result<LearnSnapshot, String>>,
    run: usize,
    edit: usize,
    /// The selection moved, so the next frame scrolls it into view.
    follow: bool,
    scroll: ModalScroll,
    scrollbar: Scrollbar,
    footer: HintBar,
    pointer: Option<Position>,
    /// Where the last frame drew the lines, and the rows each target took.
    content: Rect,
    hits: Vec<(Range<u16>, RowTarget)>,
    popup: Rect,
}

impl LearnInspector {
    pub fn new() -> Self {
        Self {
            open: false,
            live: false,
            snapshot: None,
            run: 0,
            edit: 0,
            follow: false,
            scroll: ModalScroll::new_top(),
            scrollbar: Scrollbar::default(),
            footer: HintBar::default(),
            pointer: None,
            content: Rect::default(),
            hits: Vec::new(),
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
        let selected = self.selected_run().map(|run| run.run.id);
        let on_newest = self.run == 0;
        self.live = live;
        self.snapshot = Some(snapshot);
        let runs = self.runs();
        self.run = match on_newest {
            true => 0,
            false => selected
                .and_then(|id| runs.iter().position(|run| run.run.id == id))
                .unwrap_or(0),
        };
        if self.selected_run().map(|run| run.run.id) != selected {
            self.edit = 0;
        }
        self.edit = self.edit.min(
            self.selected_run()
                .map_or(0, |run| run.edits.len().saturating_sub(1)),
        );
    }

    fn runs(&self) -> &[LearnRun] {
        match &self.snapshot {
            Some(Ok(snapshot)) => &snapshot.runs,
            _ => &[],
        }
    }

    fn selected_run(&self) -> Option<&LearnRun> {
        self.runs().get(self.run)
    }

    fn selected_edit(&self) -> Option<&StoredEdit> {
        self.selected_run()?.edits.get(self.edit)
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> LearnAction {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return LearnAction::Close,
            KeyCode::Up | KeyCode::Char('k') => self.select_run(-1),
            KeyCode::Down | KeyCode::Char('j') => self.select_run(1),
            KeyCode::Left | KeyCode::Char('h') => self.select_edit(-1),
            KeyCode::Right | KeyCode::Char('l') => self.select_edit(1),
            KeyCode::Char('n') => return self.unless_paused(LearnAction::RunNow),
            KeyCode::Char('d') => return self.unless_paused(LearnAction::DreamNow),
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
                self.scroll.handle_key(key);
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

    fn select_run(&mut self, delta: isize) {
        self.pick_run(self.run.saturating_add_signed(delta));
    }

    fn pick_run(&mut self, run: usize) {
        let run = run.min(self.runs().len().saturating_sub(1));
        if run != self.run {
            self.run = run;
            self.edit = 0;
        }
        self.follow = true;
    }

    fn select_edit(&mut self, delta: isize) {
        self.pick_edit(self.edit.saturating_add_signed(delta));
    }

    fn pick_edit(&mut self, edit: usize) {
        let last = self
            .selected_run()
            .map_or(0, |run| run.edits.len().saturating_sub(1));
        self.edit = edit.min(last);
        self.follow = true;
    }

    pub fn scroll(&mut self, delta: i32) {
        self.scroll.scroll(delta);
    }

    /// A click selects the run or change under it, and a click on the
    /// selected run opens its transcript, as `Enter` does. A footer hint
    /// presses its key.
    pub fn handle_mouse(&mut self, event: MouseEvent) -> LearnAction {
        match self.scrollbar.handle(&event) {
            ScrollbarMouse::Ignored => {}
            ScrollbarMouse::Consumed => return LearnAction::Consumed,
            ScrollbarMouse::ScrollTo(top) => {
                self.scroll.scroll_to(top as u16);
                return LearnAction::Consumed;
            }
        }
        let at = Position::new(event.column, event.row);
        self.pointer = Some(at);
        if let Some(key) = self.footer.handle_mouse(event) {
            return self.handle_key(key);
        }
        match event.kind {
            MouseEventKind::ScrollUp => self.scroll(-1),
            MouseEventKind::ScrollDown => self.scroll(1),
            MouseEventKind::Down(MouseButton::Left) => match self.target_at(at) {
                Some(RowTarget::Run(run)) if run == self.run => return self.transcript(),
                Some(RowTarget::Run(run)) => self.pick_run(run),
                Some(RowTarget::Edit(edit)) => self.pick_edit(edit),
                None => {}
            },
            _ => {}
        }
        LearnAction::Consumed
    }

    /// The row under `at`, measured against the frame last drawn.
    fn target_at(&self, at: Position) -> Option<RowTarget> {
        if !self.content.contains(at) {
            return None;
        }
        let row = (at.y - self.content.y).saturating_add(self.scroll.offset());
        self.hits
            .iter()
            .find(|(rows, _)| rows.contains(&row))
            .map(|(_, target)| *target)
    }

    pub fn view(&mut self, frame: &mut Frame, area: Rect) -> Rect {
        if !self.open {
            return Rect::default();
        }
        grab_scope!("learn_inspector", area);

        let theme = theme::current();
        let hovered = self.pointer.and_then(|at| self.target_at(at));
        let mut body = self.body(&theme, Timestamp::now().as_millisecond());
        for (line, target) in body.lines.iter_mut().zip(&body.targets) {
            if hovered.is_some() && *target == hovered {
                line.style = hover_style(line.style, true);
            }
        }
        let width = Modal::inner_width(area.width, WIDTH_PERCENT)
            .saturating_sub(H_PAD * 2)
            .max(1);
        let rows = visual_rows(&body.lines, width);
        let total = rows.total.min(u16::MAX - CHROME_LINES - FOOTER_ROWS);
        let modal = Modal {
            title: TITLE,
            width_percent: WIDTH_PERCENT,
            max_height_percent: MAX_HEIGHT_PERCENT,
        };
        let (popup, inner) = modal.render(frame, area, total + FOOTER_ROWS);
        let content = Rect {
            x: inner.x + H_PAD,
            width: inner.width.saturating_sub(H_PAD * 2),
            height: inner.height.saturating_sub(FOOTER_ROWS),
            ..inner
        };
        self.scroll.update_dimensions(total, content.height);
        if mem::take(&mut self.follow)
            && let Some(focus) = body.focus(self.run, self.edit)
        {
            let focus = u16::try_from(focus).unwrap_or(u16::MAX);
            self.scroll
                .reveal_and_hold(rows.row_of(focus), rows.height_of(focus));
        }
        self.hits = body
            .targets
            .iter()
            .zip(0u16..)
            .filter_map(|(target, line)| {
                let top = rows.row_of(line);
                Some((top..top.saturating_add(rows.height_of(line)), (*target)?))
            })
            .collect();
        let offset = self.scroll.offset();
        frame.render_widget(
            Paragraph::new(body.lines)
                .style(Style::new().fg(theme.foreground))
                .wrap(Wrap { trim: false })
                .scroll((offset, 0)),
            content,
        );
        pointer::mark_rows(
            content,
            offset,
            self.hits
                .iter()
                .map(|(rows, _)| (rows.start, rows.len() as u16)),
            PointerShape::Pointer,
        );
        self.scrollbar.draw(frame, inner, total, offset);
        let footer = Rect {
            y: inner.bottom().saturating_sub(FOOTER_ROWS),
            height: FOOTER_ROWS.min(inner.height),
            ..content
        };
        self.footer.draw(frame, footer, HINTS.to_vec());

        self.content = content;
        self.popup = popup;
        popup
    }

    fn body(&self, theme: &Theme, now_ms: i64) -> Body {
        let mut body = Body::default();
        let snapshot = match &self.snapshot {
            None => {
                body.push(Line::styled(READING, theme.status_dim), None);
                return body;
            }
            Some(Err(error)) => {
                let text = format!("{READ_FAILED}{}", escape_terminal_controls(error));
                body.push(Line::styled(text, theme.tool_error), None);
                return body;
            }
            Some(Ok(snapshot)) => snapshot,
        };
        for line in header_lines(snapshot, self.live, now_ms, theme) {
            body.push(line, None);
        }
        body.push(Line::default(), None);
        if snapshot.runs.is_empty() {
            body.push(Line::styled(NO_RUNS, theme.status_dim), None);
            return body;
        }
        for (index, run) in snapshot.runs.iter().enumerate() {
            let selected = index == self.run;
            body.push(run_line(run, selected, theme), Some(RowTarget::Run(index)));
            if selected {
                detail_lines(run, self.edit, theme, &mut body);
            }
        }
        body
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

fn header_lines(
    snapshot: &LearnSnapshot,
    live: bool,
    now_ms: i64,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let (state, style) = match (snapshot.paused(), live) {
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
    ]
}

fn age(millis: i64) -> String {
    format_elapsed(u64::try_from(millis.max(0) / MILLIS_PER_SECOND).unwrap_or_default())
}

fn run_line(run: &LearnRun, selected: bool, theme: &Theme) -> Line<'static> {
    let outcome = match run.run.finished_ms {
        None => RUNNING,
        Some(_) => run.run.outcome.as_str(),
    };
    let outcome_style = match outcome {
        LEARNED => theme.tool_success,
        PARTIAL | CONFLICT => theme.tool_warning,
        FAILED => theme.tool_error,
        _ => theme.status_dim,
    };
    let mut spans = vec![
        Span::styled(mark(selected), theme.accent),
        Span::styled(clock(run.run.started_ms), theme.timestamp),
        Span::raw("  "),
        Span::styled(escape_terminal_controls(outcome), outcome_style),
    ];
    if !run.run.model.is_empty() {
        spans.push(Span::styled(
            format!("{SEPARATOR}{}", escape_terminal_controls(&run.run.model)),
            theme.tool_dim,
        ));
    }
    if run.run.tokens > 0 {
        let tokens = u32::try_from(run.run.tokens).unwrap_or(u32::MAX);
        spans.push(Span::styled(
            format!("{SEPARATOR}{}", token_label(tokens)),
            theme.tool_dim,
        ));
    }
    spans.push(Span::raw(format!("{SEPARATOR}{}", edit_counts(&run.edits))));
    let line = Line::from(spans);
    if selected {
        line.style(theme.item_selected)
    } else {
        line
    }
}

/// `project 1 · memory 2 · skill 1`, in the order targets are listed
/// everywhere else, skill drafts last.
fn edit_counts(edits: &[StoredEdit]) -> String {
    let counts: Vec<String> = LearningTarget::ALL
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
        .collect();
    match counts.is_empty() {
        true => NO_CHANGES.to_owned(),
        false => counts.join(SEPARATOR),
    }
}

/// `proposed 4 · applied 2 · dropped 2: cites no history 1, too long 1`,
/// leaving out what is zero. `None` when everything is.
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
    let mut reasons: BTreeMap<&str, usize> = BTreeMap::new();
    for dropped in &run.dropped {
        *reasons.entry(dropped.reason.as_str()).or_default() += 1;
    }
    if !reasons.is_empty() {
        let reasons: Vec<String> = reasons
            .into_iter()
            .map(|(reason, count)| format!("{} {count}", escape_terminal_controls(reason)))
            .collect();
        parts.push(format!(
            "{DROPPED} {}: {}",
            run.dropped.len(),
            reasons.join(REASON_SEPARATOR)
        ));
    }
    (!parts.is_empty()).then(|| parts.join(SEPARATOR))
}

/// Pushes the run's summary, counts, changes and dropped items.
fn detail_lines(run: &LearnRun, selected: usize, theme: &Theme, body: &mut Body) {
    if !run.run.summary.is_empty() {
        body.push(
            Line::styled(
                format!(
                    "{EDIT_INDENT}{}",
                    escape_terminal_controls(&run.run.summary)
                ),
                theme.tool_dim,
            ),
            None,
        );
    }
    if let Some(counts) = count_line(run) {
        body.push(
            Line::styled(format!("{EDIT_INDENT}{counts}"), theme.status_dim),
            None,
        );
    }
    for (index, edit) in run.edits.iter().enumerate() {
        let target = Some(RowTarget::Edit(index));
        body.push(edit_line(edit, index == selected, theme), target);
        for line in diff_lines(edit, index == selected, theme) {
            body.push(line, target);
        }
    }
    if !run.dropped.is_empty() {
        body.push(
            Line::styled(format!("{EDIT_INDENT}{DROPPED_SECTION}"), theme.keybind_key),
            None,
        );
        for dropped in &run.dropped {
            body.push(
                Line::from(vec![
                    Span::styled(
                        format!(
                            "{DETAIL_INDENT}{}: ",
                            escape_terminal_controls(&dropped.target)
                        ),
                        theme.tool_dim,
                    ),
                    Span::raw(escape_terminal_controls(&dropped.item)),
                    Span::styled(
                        format!(" ({})", escape_terminal_controls(&dropped.reason)),
                        theme.status_dim,
                    ),
                ]),
                None,
            );
        }
    }
}

fn edit_line(edit: &StoredEdit, selected: bool, theme: &Theme) -> Line<'static> {
    let refs =
        serde_json::from_str::<Vec<String>>(&edit.edit.evidence).map_or(0, |refs| refs.len());
    let unit = if refs == 1 { ONE_REF } else { REFS };
    let mut spans = vec![
        Span::raw(EDIT_INDENT),
        Span::styled(mark(selected), theme.accent),
        Span::styled(
            escape_terminal_controls(&edit.edit.target),
            theme.keybind_key,
        ),
        Span::raw("  "),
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

fn diff_line(sign: &str, text: &str, style: Style) -> Line<'static> {
    Line::styled(
        format!("{DETAIL_INDENT}{sign}{}", escape_terminal_controls(text)),
        style,
    )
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
            at.to_zoned(TimeZone::system())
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
        ADDED, ALREADY_REVERTED, DETAIL_INDENT, Dropped, H_PAD, HINTS, KeyCode, KeyEvent, LEARNED,
        LearnAction, LearnInspector, LearnRun, LearnSnapshot, LearningProject, LearningRun,
        LearningTarget, Line, Modal, MouseButton, MouseEvent, MouseEventKind, NEW_NOTE, NO_CHANGES,
        NO_RUNS, NOTHING_SELECTED, PAUSED_NO_RUN, Position, REMOVED, REWROTE_NOTE, Rect, RowTarget,
        RunCounts, StoredEdit, WIDTH_PERCENT, count_line, diff_lines, run_line, theme,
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
    const TRANSCRIPT_HINT: usize = 0;
    const CLOSE_HINT: usize = 5;
    const NARROW_TERMINAL: u16 = 80;
    const NOT_DRAWN: &str = "the row was drawn";
    const TOO_LONG_REASON: &str = "too long";
    const NO_EVIDENCE_REASON: &str = "cites no history";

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
        &[TOO_LONG_REASON, NO_EVIDENCE_REASON, NO_EVIDENCE_REASON],
        Some("proposed 3 \u{b7} applied 1 \u{b7} screened out 4 \u{b7} dropped 3: cites no history 2, too long 1") ;
        "what_became_of_each_item"
    )]
    fn a_run_counts_what_became_of_its_items(
        counts: RunCounts,
        reasons: &[&str],
        expected: Option<&str>,
    ) {
        let mut counted = run(Vec::new());
        counted.counts = counts;
        counted.dropped = reasons
            .iter()
            .map(|reason| Dropped {
                target: LearningTarget::Memory.as_str().to_owned(),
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
            }),
            true,
        );
        assert_eq!(
            press(&mut inspector, KeyCode::Char('t')),
            LearnAction::Transcript(RUN_ID + 1)
        );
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
            }),
            true,
        );
        assert_eq!(inspector.selected_edit(), edits.get(1));
    }

    #[test]
    fn no_runs_says_so() {
        let inspector = inspector(Vec::new());
        let body = inspector.body(&theme::current(), 0);
        assert!(text(&body.lines).contains(NO_RUNS));
        assert_eq!(body.focus(0, 0), None);
    }

    fn draw(inspector: &mut LearnInspector) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(SCREEN_WIDTH, SCREEN_HEIGHT)).unwrap();
        terminal
            .draw(|frame| {
                inspector.view(frame, frame.area());
            })
            .unwrap();
        terminal.backend().buffer().clone()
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

    fn row_of(inspector: &LearnInspector, target: RowTarget) -> Position {
        let (rows, _) = inspector
            .hits
            .iter()
            .find(|(_, at)| *at == target)
            .expect(NOT_DRAWN);
        Position::new(
            inspector.content.x,
            inspector.content.y + rows.start - inspector.scroll.offset(),
        )
    }

    fn two_runs() -> LearnInspector {
        let older = run(Vec::new());
        let mut newer = run(Vec::new());
        newer.run.id = RUN_ID + 1;
        inspector(vec![newer, older])
    }

    #[test]
    fn a_click_selects_a_run_and_a_second_opens_its_transcript() {
        let mut inspector = two_runs();
        draw(&mut inspector);
        let older = row_of(&inspector, RowTarget::Run(1));

        assert_eq!(click(&mut inspector, older), LearnAction::Consumed);
        assert_eq!(inspector.selected_run().map(|run| run.run.id), Some(RUN_ID));
        draw(&mut inspector);
        let older = row_of(&inspector, RowTarget::Run(1));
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
        let change = row_of(&inspector, RowTarget::Edit(1));
        let diff = Position::new(change.x, change.y + 1);

        click(&mut inspector, diff);
        assert_eq!(inspector.selected_edit(), edits.get(1));
    }

    #[test]
    fn the_row_under_the_pointer_is_marked() {
        let mut inspector = two_runs();
        draw(&mut inspector);
        let (newer, older) = (
            row_of(&inspector, RowTarget::Run(0)),
            row_of(&inspector, RowTarget::Run(1)),
        );
        inspector.handle_mouse(mouse(MouseEventKind::Moved, older));
        let buffer = draw(&mut inspector);

        let reversed = |at: Position| buffer[at].modifier.contains(Modifier::REVERSED);
        assert!(reversed(older));
        assert!(!reversed(newer));
    }

    #[test_case(TRANSCRIPT_HINT => LearnAction::Transcript(RUN_ID + 1); "transcript")]
    #[test_case(CLOSE_HINT => LearnAction::Close; "close")]
    fn a_footer_hint_presses_its_key(hint: usize) -> LearnAction {
        let mut inspector = two_runs();
        draw(&mut inspector);
        let footer = Rect {
            y: inspector.content.bottom(),
            height: 1,
            ..inspector.content
        };
        let hit = hint_hits(HINTS, footer)[hint];
        click(&mut inspector, hit.as_position())
    }

    #[test]
    fn every_hint_fits_the_narrowest_modal() {
        let width = Modal::inner_width(NARROW_TERMINAL, WIDTH_PERCENT).saturating_sub(H_PAD * 2);
        let footer = Rect::new(0, 0, width, 1);
        assert_eq!(hint_hits(HINTS, footer).len(), HINTS.len());
    }
}
