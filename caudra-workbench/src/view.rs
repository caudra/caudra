//! Painting the workbench.
//!
//! Kept apart from the state and the keymap because it is the only part that
//! knows about terminal columns, and because the layout it records in
//! [`PaneRects`] is what paging and scrolling read back.

use std::ops::Range;

use caudra_files::scm::graph::{GraphRow, RowKind};
use caudra_grab::grab_scope;
use caudra_highlight::StyledSegment;
use ratatui::Frame;
use ratatui::buffer::Buffer as Surface;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Widget;
use unicode_width::UnicodeWidthStr;

use crate::editor::rendered::PaintMarkdown;
use crate::editor::text_field::TextField;
use crate::editor::{DiffKind, DiffStatus, Editor, Tab, VisualRow, render};
use crate::explorer::{Explorer, ExplorerSection};
use crate::fs::backend::WorkbenchPath;
use crate::fs::tree::{GitMark, Row as TreeRow};
use crate::menu::{Item, Menu};
use crate::scm::diff::DiffRow;
use crate::scm::graph::{self, History, LANE_WIDTH, Stroke};
use crate::scm::hunk::ChangeDiff;
use crate::scm::repo::{Change, CommitPath, Ref, RefKind};
use crate::scm::tree::{Dir, SEPARATOR};
use crate::scm::{RENAMED_FROM, Row as ScmRow, Scm, Section, source_label};
use crate::scroll::ScrollHint;
use crate::search::engine::Hit;
use crate::search::{Field as SearchField, Row as SearchRow, Search};
use crate::{
    Ask, Bar, Choice, DeleteTarget, Drag, Focus, FocusedField, SidebarView, Workbench,
    WorkbenchStyles, chrome, keys, layout, layout_sections,
};

pub(crate) const HINT_GAP: &str = "  ";
const EMPTY_EDITOR_HINT: &str = "No file open";
/// Stands where the caret's line and column would, since the rendered view has
/// neither.
pub(crate) const RENDERED_STATUS: &str = "Rendered";
const NO_CHANGES: &str = "No changes";
const DIGIT_GROUP: usize = 3;
const DIGIT_SEPARATOR: char = ',';
pub(crate) const NOT_A_REPOSITORY: &str = "Not a Git repository";
const SEARCH_PROMPT: &str = "Search  ";
const INCLUDE_PROMPT: &str = "Files   ";
const SEARCHING: &str = "Searching\u{2026}";
const SEARCH_HINT: &str = "Type a query, then Enter";
const TRUNCATED: &str = " (truncated)";
const CASE_TOGGLE: &str = "Aa";
const WORD_TOGGLE: &str = "ab";
const REGEX_TOGGLE: &str = ".*";
/// Every workbench field has a label beside it to say what it wants instead.
const NO_PLACEHOLDER: &str = "";
const SUMMARY_GAP: &str = " ";
/// The graph column never takes more than this fraction of a row: past it,
/// lanes fold into one slot rather than squeeze the summary.
const GRAPH_SHARE: usize = 3;
/// The least of a commit row's room its ref badges keep against a long
/// summary, as a fraction of it.
const BADGE_SHARE: usize = 3;
const BADGE_OPEN: &str = "[";
const BADGE_CLOSE: &str = "]";
/// Counts the refs that had no room for a badge of their own.
const MORE_REFS: &str = "+";
const INCOMING_LABEL: &str = "\u{2193} Incoming changes";
const OUTGOING_LABEL: &str = "\u{2191} Outgoing changes";
const TREE_LABEL: &str = "TREE";
const FLAT_LABEL: &str = "FLAT";
const FOLD_LABEL: &str = "FOLD";
const TREE_HINT: &str = "tree";
const FLAT_HINT: &str = "flat";
const RAW_DIFF_HINT: &str = "raw diff";
const SUMMARY_HINT: &str = "summary";
const COUNT_GAP: &str = " ";
const EMPTY_TREE: &str = "Nothing to show";
const LOADING_TREE: &str = "Loading remote files…";
const DIRTY_MARK: &str = "\u{25cf}";
const AGENT_MARK: &str = "\u{25e6}";
pub(crate) const EXPANDED_MARK: &str = "\u{25be} ";
pub(crate) const COLLAPSED_MARK: &str = "\u{25b8} ";
/// Trails the subject of a commit whose message says more than its subject, so
/// the graph says which rows are worth opening.
const BODY_MARK: &str = " \u{00b6}";
pub(crate) const LEAF_INDENT: &str = "  ";
const DEPTH_INDENT: usize = 2;
/// One nesting level of the explorer, drawn as a rule rather than as air so a
/// deep row says which folder it belongs to.
pub(crate) const GUIDE: &str = "\u{2502} ";
const GUTTER_GAP: u16 = 1;
/// The columns a diff pane needs before a second gutter of line numbers is
/// worth what it takes away from the code.
const MIN_CODE_COLUMNS: u16 = 60;
const MARK_UNCHANGED: char = ' ';
const MARK_REMOVED: char = '-';
const MARK_ADDED: char = '+';
/// A line the alignment matched whose whitespace moved. Neither side of it is
/// new, so neither `-` nor `+` describes it.
const MARK_REINDENTED: char = '~';
/// A line whose block moved elsewhere in the file, on either end of the move.
const MARK_MOVED: char = '>';
const CONFLICT_NOTICE: &str = "Changed on disk since it was opened";
pub(crate) const SYNTAX_PENDING: &str = "Computing syntax diff\u{2026}";
pub(crate) const LINE_DIFF: &str = "Line diff because ";
const FIND_PROMPT: &str = "Find: ";
const GOTO_PROMPT: &str = "Go to line: ";
const NO_MATCHES: &str = "No results";
pub(crate) const TAB_GAP: &str = " ";
const CLOSE_MARK: &str = "\u{d7}";
/// The handle on the context menu, kept at the left of every tree row and
/// every tab so the menu is something to reach for rather than something to
/// know about.
pub(crate) const MENU_MARK: &str = "\u{22ee}";
pub(crate) const MORE_LEFT: &str = "\u{2039}";
pub(crate) const MORE_RIGHT: &str = "\u{203a}";
pub(crate) const STAGE_MARK: &str = "+";
pub(crate) const UNSTAGE_MARK: &str = "-";
pub(crate) const OPEN_MARK: &str = "\u{2197}";
pub(crate) const REVERT_MARK: &str = "\u{21ba}";
pub(crate) const SOURCE_MARK: &str = "\u{2387}";
pub(crate) const FETCH_MARK: &str = "\u{21e3}";
pub(crate) const PULL_MARK: &str = "\u{2193}";
pub(crate) const PUSH_MARK: &str = "\u{2191}";
/// Between the parts of what the graph header says after its title.
const DETAIL_GAP: &str = " \u{b7} ";
const GRAPH_FIND_PROMPT: &str = "Search graph: ";
const CONTROL_GAP: &str = " ";
/// A control and the column of air either side of it, which is the step both
/// the painted strip and [`control_at`] take. Every column of it answers to the
/// control, so a click that lands beside the glyph still presses the button.
const CONTROL_WIDTH: u16 = (CONTROL_GAP.len() * 2 + 1) as u16;
/// The git letter a change row keeps on its right, and the gap that holds the
/// name off it. The letter carries that gap itself rather than leaning on the
/// air [`chrome::status_line`] leaves, so the strip in front of it begins where
/// [`control_at`] says it does.
const CHANGE_TRAILING: u16 = CONTROL_GAP.len() as u16 + 1;
const STAGE_ONLY: [Control; 1] = [Control::Stage];
const OPEN_AND_STAGE: [Control; 2] = [Control::Open, Control::Stage];
const REVERT_AND_STAGE: [Control; 2] = [Control::Revert, Control::Stage];
const OPEN_REVERT_AND_STAGE: [Control; 3] = [Control::Open, Control::Revert, Control::Stage];
const GRAPH_CONTROLS: [Control; 4] = [
    Control::Source,
    Control::Fetch,
    Control::Pull,
    Control::Push,
];
const SCROLLBAR_WIDTH: u16 = 1;
/// Narrower than this and the bar would be all there is left of the pane.
const SCROLLBAR_MIN_WIDTH: u16 = 2;
/// The search buttons in the order [`toggle_row`] paints them, which is also
/// the order [`toggle_at`] measures.
const TOGGLES: [(Toggle, &str); 3] = [
    (Toggle::Case, CASE_TOGGLE),
    (Toggle::Word, WORD_TOGGLE),
    (Toggle::Regex, REGEX_TOGGLE),
];
const PALETTE_PROMPT: &str = "> ";
const PALETTE_WIDTH: u16 = 72;
const PALETTE_ROWS: usize = 10;
/// The query row and the rule under the list.
const PALETTE_CHROME: u16 = 2;
const HORIZONTAL: &str = "\u{2500}";
const MENU_GAP: &str = " ";
/// A column of air either side of the widest label.
const MENU_PADDING: u16 = 2;
/// The rules over and under the items.
const MENU_CHROME: u16 = 2;
const UNSAVED_QUESTION: &str = " has unsaved changes";
const REVERT_QUESTION: &str = "Discard changes to ";
const REVERT_HUNK_QUESTION: &str = "Discard this hunk's changes to ";
const ONE_FILE: &str = " file?";
const MANY_FILES: &str = " files?";
const DELETE_QUESTION: &str = "Delete ";
const ONE_PATH: &str = "?";
const WITH_MORE: &str = " and the ";
const MORE_PATHS: &str = " paths under it?";
/// A rule, the question, the answers, and a rule under them.
const CONFIRM_ROWS: u16 = 4;
/// One column of air either side of the widest row.
const CONFIRM_PADDING: u16 = 1;
/// Between a hint's key and what pressing it does.
const HINT_KEY_GAP: &str = " ";
const CONFIRM_HINTS: [Hint; 2] = [(keys::ACCEPT, "choose"), (keys::CLOSE, "cancel")];
pub(crate) const MENU_HINTS: [Hint; 2] = [(keys::ACCEPT, "take"), (keys::CLOSE, "close")];
pub(crate) const NAME_HINTS: [Hint; 2] = [(keys::ACCEPT, "confirm"), (keys::CLOSE, "cancel")];
pub(crate) const PALETTE_HINTS: [Hint; 2] = [(keys::ACCEPT, "open"), (keys::CLOSE, "close")];
pub(crate) const GOTO_HINTS: [Hint; 2] = [(keys::ACCEPT, "go"), (keys::CLOSE, "cancel")];
pub(crate) const FIND_HINTS: [Hint; 2] = [(keys::ACCEPT, "next"), (keys::CLOSE, "close")];
pub(crate) const GRAPH_FIND_HINTS: [Hint; 2] = [(keys::ACCEPT, "search"), (keys::CLOSE, "cancel")];
/// A conflict tab offers its accepts as hints, so a click on one accepts the
/// side for the conflict the caret is in.
pub(crate) const MERGE_HINTS: [Hint; 6] = [
    (keys::ACCEPT_CURRENT, "current"),
    (keys::ACCEPT_INCOMING, "incoming"),
    (keys::ACCEPT_BOTH, "both"),
    (keys::NEXT_CONFLICT, "next"),
    (keys::MARK_RESOLVED, "resolve"),
    (keys::CLOSE, "back"),
];
pub(crate) const CHOOSER_HINTS: [Hint; 2] =
    [(keys::MARK_RESOLVED, "choose"), (keys::CLOSE, "back")];

/// A key the status row offers, and what pressing it does. The key travels
/// with its label, so a click on a hint presses exactly the key it reads.
pub(crate) type Hint = (keys::Bind, &'static str);

/// One of the search view's three buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Toggle {
    Case,
    Word,
    Regex,
}

impl Workbench {
    pub fn view(&mut self, frame: &mut Frame, area: Rect) {
        grab_scope!("workbench_view", area);
        self.panes = layout(area, self.sidebar_width, self.sidebar_collapsed);
        let panes = self.panes;
        self.switcher.clear();
        self.cut_rows.clear();
        let buf = frame.buffer_mut();
        chrome::fill(buf, area, self.styles.background);

        if let Some(sidebar) = panes.sidebar {
            self.render_sidebar(buf, sidebar);
        }
        if let Some(separator) = panes.separator {
            chrome::vertical_rule(buf, separator, self.styles.border);
        }
        if self.sidebar == SidebarView::Transfer {
            self.render_transfer(buf, panes.editor);
            self.render_transfer_status(buf, panes.status);
            return;
        }
        self.render_editor(buf, panes.editor);
        self.render_status(buf, panes.status);
        self.render_menu(buf, area);
    }

    /// The context menu, drawn over every pane because it can be asked for in
    /// any of them. The dialog is painted inside the editor and still wins,
    /// since a menu never opens while a question is standing.
    fn render_menu(&mut self, buf: &mut Surface, area: Rect) {
        let Some(menu) = &self.menu else {
            self.panes.menu = Rect::default();
            return;
        };
        grab_scope!("workbench_menu", area);
        let panel = menu_panel(menu, area);
        // A panel hung low enough lays its bottom rule over the status row, and
        // a press on that rule belongs to the menu rather than the hint under it.
        self.hint_hits.retain(|(hit, _)| !hit.intersects(panel));
        chrome::fill(buf, panel, self.styles.background);
        let [top, rows, bottom] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .areas(panel);
        for rule in [top, bottom] {
            chrome::render_line(
                buf,
                rule,
                Line::from(Span::styled(
                    HORIZONTAL.repeat(rule.width as usize),
                    self.styles.border,
                )),
            );
        }

        let pointed = self.hovered_row(rows);
        let inner = (rows.width as usize).saturating_sub(MENU_GAP.len());
        for (offset, item) in menu.items().iter().enumerate().take(rows.height as usize) {
            let line = match item {
                Item::Separator => Line::from(Span::styled(
                    HORIZONTAL.repeat(rows.width as usize),
                    self.styles.border,
                )),
                Item::Action(action) => {
                    let chosen = offset == menu.selected_index();
                    let mut style = match chosen {
                        true => self.styles.selected,
                        false => self.styles.text,
                    };
                    if pointed == Some(offset) && !chosen {
                        style = style.patch(self.styles.hover);
                    }
                    chrome::status_line(
                        vec![Span::styled(
                            format!("{MENU_GAP}{}", chrome::fit(menu.label(*action), inner)),
                            style,
                        )],
                        Vec::new(),
                        rows.width,
                        style,
                    )
                }
            };
            chrome::render_line(buf, line_at(rows, offset), line);
        }
        self.panes.menu = rows;
    }

    fn render_sidebar(&mut self, buf: &mut Surface, area: Rect) {
        grab_scope!("workbench_sidebar", area);
        let [header, body] =
            Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
        self.panes.header = header;
        let focused = self.focus == Focus::Sidebar;
        let context = self.header_context();
        let mut entries = SidebarView::ALL.to_vec();
        if self.transfer.available() {
            entries.push(SidebarView::Transfer);
        }
        let compact = entries
            .iter()
            .map(|view| view.title().width() + TAB_GAP.width())
            .sum::<usize>()
            > usize::from(header.width);
        let mut x = header.x;
        let switcher = entries
            .into_iter()
            .flat_map(|view| {
                let label = if compact {
                    match view {
                        SidebarView::Explorer => "1:F",
                        SidebarView::SourceControl => "2:G",
                        SidebarView::Search => "3:?",
                        SidebarView::Transfer => "4:T",
                    }
                } else {
                    view.title()
                };
                let gap = TAB_GAP.width() as u16;
                let width = label.width() as u16;
                let rect = Rect::new(x.saturating_add(gap), header.y, width, header.height);
                x = rect.right();
                if rect.right() > header.right() {
                    return Vec::new();
                }
                self.switcher.push((rect, view));
                let active = view == self.sidebar;
                let mut style = match (active, focused) {
                    (true, true) => self.styles.title,
                    (true, false) => self.styles.text,
                    (false, _) => self.styles.dim,
                };
                if self.hover.is_some_and(|at| rect.contains(at.into())) && !active {
                    style = style.patch(self.styles.hover);
                }
                vec![
                    Span::styled(TAB_GAP, self.styles.background),
                    Span::styled(label, style),
                ]
            })
            .collect();
        let mut right = Vec::new();
        if !self.transfer.available()
            && let Some(label) = self.header_button()
        {
            let pointed = self
                .hovering(header)
                .is_some_and(|at| button_at(at.0, header, context.width(), label));
            right.push(Span::styled(
                label,
                emphasized(self.styles.dim, pointed, &self.styles),
            ));
            right.push(Span::styled(TAB_GAP, self.styles.background));
        }
        if !self.transfer.available() {
            right.push(Span::styled(context, self.styles.dim));
        }
        chrome::render_line(
            buf,
            header,
            chrome::status_line(switcher, right, header.width, self.styles.dim),
        );

        if self.sidebar != SidebarView::Explorer {
            for section in ExplorerSection::ALL {
                self.scrollbar(buf, Bar::Explorer(section), None, 0, 0);
            }
        }
        match self.sidebar {
            SidebarView::Explorer => self.render_explorer(buf, body),
            SidebarView::SourceControl => self.render_scm(buf, body),
            SidebarView::Search => self.render_search(buf, body, focused),
            SidebarView::Transfer => self.render_transfer_sidebar(buf, body),
        }
    }

    /// What the sidebar header prints on its right: the branch for source
    /// control, the project's own name for the rest. A stacked explorer names
    /// the project on its own section instead. The header's button is
    /// measured against it, so the hit test asks for it too.
    pub(crate) fn header_context(&self) -> String {
        match self.sidebar {
            SidebarView::SourceControl => self.scm.head().unwrap_or_default().to_owned(),
            SidebarView::Explorer if self.explorer.is_stacked() => String::new(),
            _ => self.project_name(),
        }
    }

    fn project_name(&self) -> String {
        self.root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    /// The one button the header offers for the view that is up. The explorer
    /// folds its tree back, source control swaps how it lists paths, and
    /// search has nothing to put there.
    pub(crate) fn header_button(&self) -> Option<&'static str> {
        match self.sidebar {
            SidebarView::Explorer => Some(FOLD_LABEL),
            SidebarView::SourceControl => Some(match self.scm.is_flat() {
                true => FLAT_LABEL,
                false => TREE_LABEL,
            }),
            SidebarView::Search | SidebarView::Transfer => None,
        }
    }

    /// Two fields and a toggle row over the results, so the whole question and
    /// its answer stay visible in one column.
    fn render_search(&mut self, buf: &mut Surface, area: Rect, focused: bool) {
        grab_scope!("workbench_search", area);
        let [query, include, toggles, body] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(0),
        ])
        .areas(area);

        let typing = self.focused_field() == Some(FocusedField::Search);
        for (rect, label, field) in [
            (query, SEARCH_PROMPT, SearchField::Query),
            (include, INCLUDE_PROMPT, SearchField::Include),
        ] {
            chrome::render_line(
                buf,
                rect,
                field_row(
                    label,
                    self.search.input(field),
                    typing && self.search.field() == field,
                    &self.styles,
                    rect.width,
                ),
            );
        }
        self.panes.toggles = toggles;
        let pointed = self
            .hovering(toggles)
            .and_then(|at| toggle_at(at.0, toggles.x));
        chrome::render_line(
            buf,
            toggles,
            toggle_row(&self.search, pointed, &self.styles, toggles.width),
        );

        let height = body.height as usize;
        self.search.clamp_scroll(height);
        if !self.search.has_results() {
            self.panes.rows = body;
            let notice = match (self.search.error(), self.search.is_running()) {
                (Some(error), _) => error,
                (None, true) => SEARCHING,
                (None, false) if self.search.is_stale() => SEARCH_HINT,
                (None, false) => NO_MATCHES,
            };
            placeholder(buf, body, notice, self.styles.dim);
            return;
        }

        let total = self.search.rows().len();
        let (rows, bar) = scroll_column(self.scrollbars, body, total);
        self.panes.rows = rows;
        let scroll = self.search.scroll();
        let selected = self.search.selected_index();
        let root = self.backend_root();
        let pointed = self.hovered_row(rows);
        for (offset, row) in self
            .search
            .rows()
            .iter()
            .skip(scroll)
            .take(height)
            .enumerate()
        {
            let chosen = focused && scroll + offset == selected;
            let (line, cut) =
                search_row(&self.search, *row, &root, chosen, &self.styles, rows.width);
            let line = emphasize(line, pointed == Some(offset) && !chosen, &self.styles);
            if let Some(path) = cut {
                self.cut_rows.push((line_at(rows, offset), path));
            }
            chrome::render_line(buf, line_at(rows, offset), line);
        }
        self.scrollbar(buf, Bar::Sidebar, bar, total, scroll);
    }

    /// Three stacked sections, each with a pinned title row over a list that
    /// scrolls under it. The title stays put so the fold handle and the count
    /// never scroll out of reach.
    fn render_scm(&mut self, buf: &mut Surface, area: Rect) {
        grab_scope!("workbench_source_control", area);
        if !self.scm.is_repository() || self.scm.error().is_some() {
            let notice = self.scm.error().unwrap_or(NOT_A_REPOSITORY);
            placeholder(buf, area, notice, self.styles.dim);
            return;
        }
        let wanted = Section::ALL.map(|section| {
            Some((
                self.scm.height(section),
                self.scm.is_collapsed(section) || self.scm.count(section) == 0,
            ))
        });
        self.panes.sections = layout_sections(area, wanted);

        let cursor = self.scm.cursor();
        for (index, section) in Section::ALL.into_iter().enumerate() {
            let rects = self.panes.sections[index];
            let chosen = cursor.section == section && cursor.row.is_none();
            let pointer = self.hovering(rects.header);
            let detail = match section {
                Section::Graph => self.graph_detail(),
                _ => String::new(),
            };
            let line = section_header(
                &self.scm,
                section,
                &detail,
                chosen,
                self.scm_strip(pointer, rects.header, section, None),
                &self.styles,
                rects.header.width,
            );
            let line = emphasize(line, pointer.is_some() && !chosen, &self.styles);
            chrome::render_line(buf, rects.header, line);
            self.panes.sections[index].body = self.render_section(buf, section, rects.body);
        }
        if self.scm.is_empty() {
            let notice = Rect {
                y: self.panes.sections[Section::COUNT - 1].header.bottom(),
                height: area
                    .bottom()
                    .saturating_sub(self.panes.sections[Section::COUNT - 1].header.bottom()),
                ..area
            };
            placeholder(buf, notice, NO_CHANGES, self.styles.dim);
        }
    }

    /// What the graph header says after its title: the history it walks, how
    /// a search is going, and the fetch, pull or push running.
    pub(crate) fn graph_detail(&self) -> String {
        let mut parts = vec![source_label(self.scm.source()).to_owned()];
        parts.extend(self.scm.search_status());
        parts.extend(self.remote_ops.running().map(|op| op.running().to_owned()));
        parts.join(DETAIL_GAP)
    }

    /// Reports the rows it drew into, which is the section's body less
    /// whatever its scrollbar took.
    fn render_section(&mut self, buf: &mut Surface, section: Section, area: Rect) -> Rect {
        grab_scope!("workbench_source_control_section", area);
        let height = area.height as usize;
        self.scm.clamp_scroll(section, height);
        if height == 0 {
            return area;
        }
        let total = self.scm.rows(section).len();
        let (rows, bar) = scroll_column(self.scrollbars, area, total);
        let scroll = self.scm.scroll(section);
        let cursor = self.scm.cursor();
        let pointer = self.hovering(rows);
        let mut owner = match section {
            Section::Graph => self.scm.owner(scroll),
            _ => None,
        };
        for offset in 0..height.min(total.saturating_sub(scroll)) {
            let row = self.scm.rows(section)[scroll + offset];
            let chosen = cursor.section == section && cursor.row == Some(scroll + offset);
            let on_row = pointer.filter(|at| (at.1 - rows.y) as usize == offset);
            // A row listed under a commit or an incoming or outgoing row
            // carries its lanes down beside it, and is drawn in what the lanes
            // leave.
            let lanes = match (section, self.scm.graph_row(row)) {
                (Section::Graph, Some(graph_row)) => {
                    owner = Some(graph_row);
                    Vec::new()
                }
                (Section::Graph, None) => {
                    under_lanes(self.scm.history(), owner, &self.styles, rows.width)
                }
                _ => Vec::new(),
            };
            let (line, cut) = scm_row(
                &self.scm,
                section,
                row,
                chosen,
                self.scm_strip(on_row, rows, section, Some(row)),
                &self.styles,
                rows.width
                    .saturating_sub(chrome::spans_width(&lanes) as u16),
            );
            let line = behind(lanes, line);
            let line = emphasize(line, on_row.is_some() && !chosen, &self.styles);
            if let Some(path) = cut {
                self.cut_rows.push((line_at(rows, offset), path));
            }
            chrome::render_line(buf, line_at(rows, offset), line);
        }
        self.scrollbar(buf, Bar::Section(section), bar, total, scroll);
        rows
    }

    /// What a row shows on its right: nothing until the pointer rests on it,
    /// and then the controls it offers with whichever one the pointer is
    /// actually over. Measured with [`control_at`], so the button that lights
    /// up is the button a click presses.
    fn scm_strip(
        &self,
        at: Option<(u16, u16)>,
        rect: Rect,
        section: Section,
        row: Option<ScmRow>,
    ) -> Strip {
        let Some(at) = at else {
            return Strip::default();
        };
        let controls = scm_controls(section, row);
        let trailing = match row {
            Some(row) => row_trailing(row),
            None => header_trailing(self.scm.count(section)),
        };
        Strip {
            controls,
            pointed: control_at(at.0, rect, trailing, controls),
        }
    }

    /// The project's tree alone fills the pane, as it always has. Once other
    /// sections stand beside it, each gets a pinned title over a list that
    /// scrolls under it, the way source control stacks its own.
    fn render_explorer(&mut self, buf: &mut Surface, area: Rect) {
        grab_scope!("workbench_explorer", area);
        if !self.explorer.is_stacked() {
            let project = ExplorerSection::Project;
            self.panes.explorer = Default::default();
            self.panes.explorer[project.index()].body = self.render_tree(buf, project, area);
            for section in [ExplorerSection::Caudra, ExplorerSection::Folders] {
                self.scrollbar(buf, Bar::Explorer(section), None, 0, 0);
            }
            return;
        }
        let wanted = ExplorerSection::ALL.map(|section| self.explorer.wanted(section));
        self.panes.explorer = layout_sections(area, wanted);
        let project = self.project_name();
        for section in ExplorerSection::ALL {
            let rects = self.panes.explorer[section.index()];
            if rects.header.is_empty() {
                self.scrollbar(buf, Bar::Explorer(section), None, 0, 0);
                continue;
            }
            let chosen = self.explorer.active() == section && self.explorer.on_header();
            let line = explorer_header(
                &Explorer::title(section, &project),
                self.explorer.is_collapsed(section),
                chosen,
                &self.styles,
                rects.header.width,
            );
            let pointed = self.hovering(rects.header).is_some();
            let line = emphasize(line, pointed && !chosen, &self.styles);
            chrome::render_line(buf, rects.header, line);
            self.panes.explorer[section.index()].body = self.render_tree(buf, section, rects.body);
        }
    }

    /// Reports the rows it drew into, which is `area` less whatever its
    /// scrollbar took.
    fn render_tree(&mut self, buf: &mut Surface, section: ExplorerSection, area: Rect) -> Rect {
        grab_scope!("workbench_explorer_section", area);
        let height = area.height as usize;
        let bar = Bar::Explorer(section);
        if height == 0 {
            self.scrollbar(buf, bar, None, 0, 0);
            return area;
        }
        self.section_tree_mut(section).clamp_scroll(height);
        let tree = self.explorer.tree(&self.tree, section);
        if tree.rows().is_empty() {
            let loading = section == ExplorerSection::Project
                && self.remote_backend.is_some()
                && !self.remote_pending.is_empty();
            let notice = if loading { LOADING_TREE } else { EMPTY_TREE };
            placeholder(buf, area, notice, self.styles.dim);
            self.scrollbar(buf, bar, None, 0, 0);
            return area;
        }
        let total = tree.rows().len();
        let (rows, column) = scroll_column(self.scrollbars, area, total);
        let scroll = tree.scroll();
        let selected = tree.selected_index();
        // Only the section the cursor is in marks a row: every tree keeps a
        // selection of its own, and three marked rows would say nothing.
        let active = self.explorer.active() == section && !self.explorer.on_header();
        let pointed = self.hovered_row(rows);
        let on_mark = self
            .hovering(rows)
            .is_some_and(|at| on_menu_mark(at.0, rows.x));
        for (offset, row) in tree.rows().iter().skip(scroll).take(height).enumerate() {
            // Not gated on the focus. The row is what the editor is showing as
            // much as it is where the arrow keys are, and a pane that drops the
            // mark the moment anything else is focused cannot answer the only
            // question it is ever asked from the editor: where am I? Which pane
            // has the focus is already on the header, which prints the view it
            // is showing in bold only while it holds it.
            let chosen = active && scroll + offset == selected;
            let marked = on_mark && pointed == Some(offset);
            let (line, cut) = tree_row(row, chosen, marked, &self.styles, rows.width);
            let line = emphasize(line, pointed == Some(offset) && !chosen, &self.styles);
            if cut {
                self.cut_rows
                    .push((line_at(rows, offset), row.name.clone()));
            }
            chrome::render_line(buf, line_at(rows, offset), line);
        }
        self.scrollbar(buf, bar, column, total, scroll);
        rows
    }

    fn render_editor(&mut self, buf: &mut Surface, area: Rect) {
        grab_scope!("workbench_editor", area);
        let [tabs, body, bar] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(u16::from(self.prompt().is_some())),
        ])
        .areas(area);

        self.panes.tabs = tabs;
        self.render_tabs(buf, tabs);
        self.render_body(buf, body);
        if let Some((label, field, focused)) = self.prompt() {
            self.render_prompt(buf, bar, label, field, focused);
        }
        self.render_palette(buf, area);
        self.render_confirm(buf, area);
    }

    /// Drawn over the editor rather than beside it, because it is a question
    /// asked of the whole project and answered by replacing what is on screen.
    fn render_palette(&mut self, buf: &mut Surface, area: Rect) {
        if !self.palette.is_open() {
            self.panes.palette = Rect::default();
            return;
        }
        grab_scope!("workbench_palette", area);
        let width = area.width.min(PALETTE_WIDTH);
        let listed = u16::try_from(self.palette.len().min(PALETTE_ROWS)).unwrap_or(u16::MAX);
        let height = (listed + PALETTE_CHROME).min(area.height);
        let panel = Rect {
            width,
            height,
            ..area
        };
        chrome::fill(buf, panel, self.styles.background);

        let [query, rows, rule] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .areas(panel);
        if !self.bars.palette.is_dragging() {
            self.palette.clamp_scroll(rows.height as usize);
        }
        let (rows, bar) = scroll_column(self.scrollbars, rows, self.palette.len());
        self.panes.palette = rows;

        chrome::render_line(
            buf,
            query,
            labelled_field(
                Span::styled(PALETTE_PROMPT, self.styles.accent),
                self.palette.query(),
                self.focused_field() == Some(FocusedField::Palette),
                &self.styles,
                usize::from(query.width),
            ),
        );
        let scroll = self.palette.scroll();
        let selected = self.palette.selected_index();
        let pointed = self.hovered_row(rows);
        for (offset, path) in self
            .palette
            .rows()
            .skip(scroll)
            .take(rows.height as usize)
            .enumerate()
        {
            let chosen = scroll + offset == selected;
            let mut style = match chosen {
                true => self.styles.selected,
                false => self.styles.dim,
            };
            if pointed == Some(offset) && !chosen {
                style = style.patch(self.styles.hover);
            }
            chrome::render_line(
                buf,
                line_at(rows, offset),
                Line::from(Span::styled(
                    chrome::fit_end(path, rows.width as usize),
                    style,
                )),
            );
        }
        self.scrollbar(buf, Bar::Palette, bar, self.palette.len(), scroll);
        chrome::render_line(
            buf,
            rule,
            Line::from(Span::styled(
                HORIZONTAL.repeat(rule.width as usize),
                self.styles.border,
            )),
        );
    }

    /// The unsaved-changes dialog, drawn over the middle of the editor because
    /// it is a question about the buffer underneath it and nothing else may be
    /// answered until it is.
    fn render_confirm(&mut self, buf: &mut Surface, area: Rect) {
        let Some(confirm) = self.confirm else {
            self.panes.confirm = Rect::default();
            return;
        };
        grab_scope!("workbench_confirm", area);
        let question = self.question(confirm.ask);
        let content = question.width().max(answers_width(confirm.ask)) as u16;
        let width = (content + CONFIRM_PADDING * 2).min(area.width);
        let height = CONFIRM_ROWS.min(area.height);
        let panel = Rect {
            x: area.x + (area.width - width) / 2,
            y: area.y + (area.height - height) / 2,
            width,
            height,
        };
        chrome::fill(buf, panel, self.styles.background);

        let [top, prompt, answers, bottom] =
            Layout::vertical([Constraint::Length(1); CONFIRM_ROWS as usize]).areas(panel);
        for rule in [top, bottom] {
            chrome::render_line(
                buf,
                rule,
                Line::from(Span::styled(
                    HORIZONTAL.repeat(rule.width as usize),
                    self.styles.border,
                )),
            );
        }

        let inner = Rect {
            x: panel.x + CONFIRM_PADDING,
            width: panel.width.saturating_sub(CONFIRM_PADDING * 2),
            ..prompt
        };
        chrome::render_line(
            buf,
            inner,
            Line::from(Span::styled(
                chrome::fit(&question, inner.width as usize),
                self.styles.text,
            )),
        );

        self.panes.confirm = Rect {
            y: answers.y,
            ..inner
        };
        let pointed = self
            .hovering(self.panes.confirm)
            .and_then(|at| confirm_at(at.0, self.panes.confirm.x, confirm.ask));
        let mut spans = Vec::new();
        for answer in confirm.ask.answers() {
            let chosen = *answer == confirm.choice;
            let mut style = match chosen {
                true => self.styles.selected,
                false => self.styles.dim,
            };
            if pointed == Some(*answer) && !chosen {
                style = style.patch(self.styles.hover);
            }
            spans.push(Span::styled(TAB_GAP, self.styles.background));
            spans.push(Span::styled(answer.label(confirm.ask), style));
        }
        chrome::render_line(buf, self.panes.confirm, Line::from(spans));
    }

    /// What the dialog is asking, which is the one place either question is
    /// spelled out.
    fn question(&self, ask: Ask) -> String {
        match ask {
            Ask::Close => format!("{}{UNSAVED_QUESTION}", self.active_title()),
            Ask::Revert => {
                let covered = self.scm.scope_len();
                let noun = match covered {
                    1 => ONE_FILE,
                    _ => MANY_FILES,
                };
                format!("{REVERT_QUESTION}{covered}{noun}")
            }
            Ask::RevertHunk => {
                let relative = self
                    .editor
                    .active()
                    .and_then(Tab::change_diff)
                    .map(ChangeDiff::relative)
                    .unwrap_or_default();
                format!("{REVERT_HUNK_QUESTION}{relative}?")
            }
            Ask::Delete(under) => self.delete_question(under),
        }
    }

    /// Names what goes, relative to the project so a deep path is still one
    /// line, and counts what goes with it when it is a folder.
    fn delete_question(&self, under: usize) -> String {
        let Some(path) = self.delete_target.as_ref().map(DeleteTarget::path) else {
            return String::new();
        };
        let named = self.relative_path(&path);
        match under {
            0 => format!("{DELETE_QUESTION}{named}{ONE_PATH}"),
            _ => format!("{DELETE_QUESTION}{named}{WITH_MORE}{under}{MORE_PATHS}"),
        }
    }

    fn render_tabs(&mut self, buf: &mut Surface, area: Rect) {
        grab_scope!("workbench_tabs", area);
        let active = self.editor.active_index();
        let shown = visible_range(&self.editor, area.width);
        let pointed = self
            .hovering(area)
            .and_then(|at| tab_at(&self.editor, at.0, area));
        let mut spans = Vec::new();
        for index in shown.clone() {
            let tab = &self.editor.tabs()[index];
            let under = pointed.filter(|hit| hit.index == index);
            let mut style = if index == active {
                self.styles.tab_active
            } else {
                self.styles.tab_inactive
            };
            if tab.preview {
                style = style.add_modifier(Modifier::ITALIC);
            }
            if under.is_some() && index != active {
                style = style.patch(self.styles.hover);
            }
            let close = self.mark_style(under, TabPart::Close);
            spans.push(Span::styled(TAB_GAP, self.styles.background));
            spans.push(Span::styled(
                MENU_MARK,
                self.mark_style(under, TabPart::Menu),
            ));
            spans.push(Span::styled(TAB_GAP, self.styles.background));
            if tab.is_dirty() {
                spans.push(Span::styled(DIRTY_MARK, self.styles.accent));
            }
            spans.push(Span::styled(format!("{}{TAB_GAP}", tab.heading()), style));
            spans.push(Span::styled(CLOSE_MARK, close));
            spans.push(Span::styled(TAB_GAP, self.styles.background));
        }
        chrome::render_line(buf, area, Line::from(spans));

        // Painted over the gap either end of the strip, which the tabs leave
        // blank, so saying there is more costs no title.
        if shown.start > 0 {
            overwrite(buf, (area.x, area.y), MORE_LEFT, self.styles.dim);
        }
        if shown.end < self.editor.tabs().len() {
            let last = area.right().saturating_sub(1);
            overwrite(buf, (last, area.y), MORE_RIGHT, self.styles.dim);
        }
    }

    /// How one of a tab's marks is painted: lit while the pointer is on it,
    /// and drawn back the rest of the time so the title stays what the tab
    /// says.
    fn mark_style(&self, under: Option<TabHit>, part: TabPart) -> Style {
        match under.is_some_and(|hit| hit.part == part) {
            true => self.styles.accent.patch(self.styles.hover),
            false => self.styles.dim,
        }
    }

    /// Records the strip the bar owns and paints it. A pane whose content fits
    /// hands over no rect, which clears the slot and with it any drag that was
    /// in flight when the content shrank.
    pub(crate) fn scrollbar(
        &mut self,
        buf: &mut Surface,
        bar: Bar,
        area: Option<Rect>,
        total: usize,
        at: usize,
    ) {
        let style = self.styles.border;
        let slot = self.bars.slot(bar);
        match area {
            Some(area) => {
                slot.place(area, total as u32, at as u32);
                slot.render(buf, style);
            }
            None => slot.place(Rect::ZERO, 0, 0),
        }
    }

    fn render_body(&mut self, buf: &mut Surface, area: Rect) {
        grab_scope!("workbench_editor_body", area);
        let focused = self.focus == Focus::Editor && self.focused_field().is_none();
        let paint_image = self.image;
        let Some(tab) = self.editor.active_mut() else {
            self.panes.text = Rect::default();
            placeholder(buf, area, EMPTY_EDITOR_HINT, self.styles.dim);
            return;
        };
        if let Some(notice) = tab.notice() {
            let reason = notice.reason();
            self.panes.text = Rect::default();
            let picture_area = Rect {
                height: area.height.saturating_sub(1),
                ..area
            };
            match paint_image
                .zip(tab.path.local())
                .and_then(|(paint, path)| paint(path, &mut tab.image, picture_area))
            {
                Some(picture) => {
                    for (offset, line) in picture.lines.into_iter().enumerate() {
                        chrome::render_line(buf, line_at(picture.geometry.area, offset), line);
                    }
                    let status = format!(
                        "{}  +/− zoom  0 fit  1 actual  arrows/drag pan  s sampling",
                        picture.status
                    );
                    placeholder(
                        buf,
                        line_at(area, area.height.saturating_sub(1).into()),
                        &status,
                        self.styles.dim,
                    );
                }
                None => {
                    tab.image.clear_geometry();
                    placeholder(buf, area, reason, self.styles.dim);
                }
            }
            return;
        }
        if tab.is_rendered()
            && let Some(paint) = self.markdown
        {
            self.render_rendered(buf, area, paint);
            return;
        }
        let body = paint_tab(
            buf,
            area,
            tab,
            &self.styles,
            focused,
            self.wrap,
            self.scrollbars,
        );
        self.panes.text = body.text;
        self.text_bar(buf, body.bar, body.lines, body.first);
    }

    /// Hangs the text bar beside `lines` rows of which `first` tops the pane.
    pub(crate) fn text_bar(
        &mut self,
        buf: &mut Surface,
        bar: Option<Rect>,
        lines: usize,
        first: usize,
    ) {
        self.bars
            .text
            .set_hint(ScrollHint::lines(first as u32 + 1, lines as u32));
        self.scrollbar(buf, Bar::Text, bar, lines, first);
    }

    /// The active tab painted the way the transcript shows Markdown. There is
    /// no gutter, since a painted row is no source line to number.
    fn render_rendered(&mut self, buf: &mut Surface, area: Rect, paint: PaintMarkdown) {
        // Wrapped as though the bar were up, so a document that grows past the
        // pane never rewraps under the reader.
        let (text, _) = scroll_column(self.scrollbars, area, usize::MAX);
        self.panes.text = text;
        let rows = text.height as usize;
        let theme_generation = self.theme_generation;
        let Some(view) = self
            .editor
            .active_mut()
            .and_then(|tab| tab.rendered(text.width, theme_generation, paint))
        else {
            return;
        };
        if self.drag == Drag::Text && !view.is_selecting() {
            self.drag = Drag::None;
        }
        let (top, total) = (view.top(rows), view.lines().len());
        for (offset, line) in view.lines()[top..].iter().take(rows).enumerate() {
            line.render(line_at(text, offset), buf);
            if let Some(columns) = view.selection_columns(top + offset) {
                for column in columns.start..columns.end.min(text.width as usize) {
                    buf[(text.x + column as u16, text.y + offset as u16)]
                        .set_style(self.styles.selection);
                }
            }
        }
        let (_, bar) = scroll_column(self.scrollbars, area, total);
        self.bars
            .text
            .set_hint(ScrollHint::lines(top as u32 + 1, total as u32));
        self.scrollbar(buf, Bar::Text, bar, total, top);
    }

    fn render_prompt(
        &self,
        buf: &mut Surface,
        area: Rect,
        label: &'static str,
        field: &TextField,
        focused: bool,
    ) {
        grab_scope!("workbench_prompt", area);
        let right = match self.editor.active().map(|tab| &tab.find) {
            Some(find) if find.is_open() && !find.query().is_empty() => match find.position() {
                Some((at, total)) => vec![Span::styled(format!("{at}/{total}"), self.styles.dim)],
                None => vec![Span::styled(NO_MATCHES, self.styles.error)],
            },
            _ => Vec::new(),
        };
        let room = usize::from(area.width).saturating_sub(right.iter().map(Span::width).sum());
        let left = labelled_field(
            Span::styled(label, self.styles.accent),
            field,
            focused,
            &self.styles,
            room,
        );
        chrome::render_line(
            buf,
            area,
            chrome::status_line(left.spans, right, area.width, self.styles.dim),
        );
    }

    fn render_status(&mut self, buf: &mut Surface, area: Rect) {
        grab_scope!("workbench_status", area);
        let half = area.width as usize / 2;
        let left = match (&self.flash, self.editor.active()) {
            (Some(message), _) => vec![Span::styled(chrome::fit(message, half), self.styles.error)],
            (None, _)
                if self.sidebar == SidebarView::SourceControl
                    && self.scm.repository_state().is_some() =>
            {
                vec![Span::styled(
                    chrome::fit(&self.scm.repository_state().unwrap_or_default(), half),
                    self.styles.dim,
                )]
            }
            (None, Some(tab)) => {
                let named = match &tab.label {
                    Some(label) => label.status.clone(),
                    None => self.relative_path(&tab.path),
                };
                status_left(tab, &named, &self.styles, half)
            }
            (None, None) => vec![Span::styled(
                chrome::fit_end(&self.backend_root().display(), half),
                self.styles.dim,
            )],
        };

        let right = match self.editor.active() {
            Some(tab) if tab.is_rendered() => vec![Span::styled(RENDERED_STATUS, self.styles.dim)],
            Some(tab) => {
                let cursor = tab.buffer.cursor();
                vec![Span::styled(
                    format!(
                        "Ln {}, Col {}  {}",
                        cursor.line + 1,
                        cursor.col + 1,
                        tab.line_ending().label()
                    ),
                    self.styles.dim,
                )]
            }
            None => Vec::new(),
        };
        let offered = self.status_hints();
        self.render_status_row(buf, area, left, right, &offered);
    }

    /// Lays `offered` out after `right`, at the end of the status row, and
    /// records where each one landed so a click presses what the row says.
    /// The hint under the pointer is lit whole, key and description together.
    /// A row too narrow for its right group drops it, and with it every hint,
    /// so nothing the reader cannot see is left to press.
    pub(crate) fn render_status_row(
        &mut self,
        buf: &mut Surface,
        area: Rect,
        left: Vec<Span<'static>>,
        mut right: Vec<Span<'static>>,
        offered: &[Hint],
    ) {
        let rects = hint_rects(offered, area);
        let lit = rects.iter().position(|rect| self.hovering(*rect).is_some());
        right.extend(hints(offered, lit, &self.styles));
        self.hint_hits = match chrome::fits(&left, &right, area.width) {
            true => rects
                .into_iter()
                .zip(offered.iter().map(|(bind, _)| *bind))
                .collect(),
            false => Vec::new(),
        };
        chrome::render_line(
            buf,
            area,
            chrome::status_line(left, right, area.width, self.styles.dim),
        );
    }

    /// What the status row offers, whichever view is drawing it.
    pub(crate) fn offered_hints(&self) -> Vec<Hint> {
        match self.sidebar {
            SidebarView::Transfer => self.transfer.hints(),
            _ => self.status_hints(),
        }
    }

    /// The key that switches a diff tab between its change summary and the
    /// raw diff, when it has both.
    fn summary_hint(&self) -> Option<Hint> {
        let tab = self.editor.active().filter(|tab| tab.has_summary())?;
        let other = match tab.shows_summary() {
            true => RAW_DIFF_HINT,
            false => SUMMARY_HINT,
        };
        Some((keys::TOGGLE_RENDERED, other))
    }

    /// What the status bar offers, which is whatever the focused pane can do.
    /// Anything standing over the panes answers first, in the order
    /// [`Workbench::handle_key`] offers it a key, since that is what the next
    /// key, or a click on one of these, will reach.
    fn status_hints(&self) -> Vec<Hint> {
        let standing = match self.focused_field() {
            Some(FocusedField::Name) => Some(NAME_HINTS),
            _ if self.confirm.is_some() => Some(CONFIRM_HINTS),
            _ if self.menu.is_some() => Some(MENU_HINTS),
            Some(FocusedField::Palette) => Some(PALETTE_HINTS),
            Some(FocusedField::Goto) => Some(GOTO_HINTS),
            Some(FocusedField::Find) => Some(FIND_HINTS),
            Some(FocusedField::GraphFind) => Some(GRAPH_FIND_HINTS),
            Some(FocusedField::Search) | None => None,
        };
        if let Some(standing) = standing {
            return standing.to_vec();
        }
        if self.focus == Focus::Sidebar
            && self.sidebar == SidebarView::SourceControl
            && self.scm.cursor().section == Section::Graph
        {
            let mut offered = vec![(keys::OPEN_DIFF, "show"), (keys::GRAPH_SEARCH, "search")];
            let back = match self.scm.search_query() {
                Some(_) => {
                    offered.extend([
                        (keys::SEARCH_NEXT, "next"),
                        (keys::SEARCH_PREVIOUS, "previous"),
                    ]);
                    "clear"
                }
                None => "back",
            };
            if self.scm.history().ends_shallow() {
                offered.push((keys::FETCH_MORE, "fetch more"));
            }
            offered.extend([
                (keys::GRAPH_SOURCE, "source"),
                (keys::FETCH, "fetch"),
                (keys::PULL, "pull"),
                (keys::PUSH, "push"),
                (keys::CLOSE, back),
            ]);
            return offered;
        }
        if self.focus == Focus::Sidebar && self.sidebar == SidebarView::SourceControl {
            let other = match self.scm.is_flat() {
                true => TREE_HINT,
                false => FLAT_HINT,
            };
            return vec![
                (keys::STAGE_TOGGLE, "stage"),
                (keys::OPEN_DIFF, "diff"),
                (keys::OPEN_FILE, "open"),
                (keys::DISCARD, "discard"),
                (keys::TOGGLE_TREE, other),
                (keys::CLOSE, "back"),
            ];
        }
        if self.focus == Focus::Sidebar && self.sidebar == SidebarView::Search {
            let enter = if self.search.is_stale() {
                "search"
            } else {
                "open"
            };
            return vec![
                (keys::ACCEPT, enter),
                (keys::NEXT_FIELD, "files"),
                (keys::TOGGLE_CASE, "case"),
                (keys::TOGGLE_WORD, "word"),
                (keys::TOGGLE_REGEX, "regex"),
            ];
        }
        if self.focus == Focus::Editor
            && let Some(resolver) = self.editor.active().and_then(Tab::resolver)
        {
            return match resolver.is_text() {
                true => MERGE_HINTS.to_vec(),
                false => CHOOSER_HINTS.to_vec(),
            };
        }
        if self.focus == Focus::Editor
            && let Some(change) = self.editor.active().and_then(Tab::change_diff)
        {
            let mut offered = match change.staged() {
                true => vec![(keys::UNSTAGE_HUNK, "unstage hunk")],
                false => vec![
                    (keys::STAGE_HUNK, "stage hunk"),
                    (keys::REVERT_HUNK, "discard hunk"),
                ],
            };
            offered.extend(self.summary_hint());
            offered.extend([
                (keys::FIND, "find"),
                (keys::SEND_TO_COMPOSER, "send"),
                (keys::CLOSE, "back"),
            ]);
            return offered;
        }
        if self.focus == Focus::Editor {
            let mut offered = vec![(keys::SAVE, "save"), (keys::FIND, "find")];
            offered.extend(self.summary_hint());
            if let Some(tab) = self.editor.active().filter(|tab| self.renders(tab)) {
                let other = match tab.is_rendered() {
                    true => "source",
                    false => "rendered",
                };
                offered.push((keys::TOGGLE_RENDERED, other));
            }
            offered.extend([(keys::SEND_TO_COMPOSER, "send"), (keys::CLOSE, "back")]);
            return offered;
        }
        vec![
            (keys::VIEW_EXPLORER, "explorer"),
            (keys::FIND, "find"),
            (keys::SEND_TO_COMPOSER, "send"),
            (keys::CLOSE, "back"),
        ]
    }

    /// The one-line field under the editor, when something is asking for
    /// input, and whether the keys go to it, which is when it shows a caret.
    fn prompt(&self) -> Option<(&'static str, &TextField, bool)> {
        let focused = self.focused_field();
        if let Some(input) = &self.input {
            return Some((
                input.kind.label(),
                &input.value,
                focused == Some(FocusedField::Name),
            ));
        }
        if let Some(line) = &self.goto {
            return Some((GOTO_PROMPT, line, focused == Some(FocusedField::Goto)));
        }
        if let Some(line) = &self.graph_find {
            return Some((
                GRAPH_FIND_PROMPT,
                line,
                focused == Some(FocusedField::GraphFind),
            ));
        }
        let find = &self.editor.active()?.find;
        find.is_open().then(|| {
            (
                FIND_PROMPT,
                find.query(),
                focused == Some(FocusedField::Find),
            )
        })
    }
}

/// Where a click on the tab strip landed. A mark is its own target, so
/// reaching for one never selects the tab instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TabHit {
    pub(crate) index: usize,
    pub(crate) part: TabPart,
}

/// Which of a tab's three targets a column falls on. One answer rather than a
/// flag each, so a hit cannot claim to be two of them at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TabPart {
    Body,
    Menu,
    Close,
}

/// One tab's width, which is the only description of how
/// [`Workbench::render_tabs`] lays a tab out.
fn tab_width(tab: &Tab) -> usize {
    TAB_GAP.len() * 4
        + MENU_MARK.chars().count()
        + usize::from(tab.is_dirty())
        + tab.heading().chars().count()
        + CLOSE_MARK.chars().count()
}

/// The tabs the strip has room for, as many as fit ending at the active one.
/// Derived on every paint rather than stored, so the strip cannot remember a
/// position the tabs have since moved out from under.
pub(crate) fn visible_range(editor: &Editor, width: u16) -> Range<usize> {
    let Some(tab) = editor.active() else {
        return 0..0;
    };
    let tabs = editor.tabs();
    let active = editor.active_index();
    let width = width as usize;
    let mut room = width.saturating_sub(tab_width(tab));

    let mut first = active;
    while first > 0 && tab_width(&tabs[first - 1]) <= room {
        first -= 1;
        room -= tab_width(&tabs[first]);
    }
    let mut end = active + 1;
    while end < tabs.len() && tab_width(&tabs[end]) <= room {
        room -= tab_width(&tabs[end]);
        end += 1;
    }
    first..end
}

/// Which tab a click at `column` landed on, and whether it landed on that
/// tab's close mark. Measured over the tabs the strip is showing, so a click
/// answers to what is under it rather than to the tab that would have been
/// there had the strip never scrolled.
pub(crate) fn tab_at(editor: &Editor, column: u16, strip: Rect) -> Option<TabHit> {
    let shown = visible_range(editor, strip.width);
    let mut left = column.checked_sub(strip.x)? as usize;
    for index in shown {
        let width = tab_width(&editor.tabs()[index]);
        if left < width {
            // The leading gap goes to the mark. It would otherwise select the
            // tab, which the title already does, so it widens the smaller
            // target for nothing.
            let menu = TAB_GAP.len() + MENU_MARK.chars().count();
            let part = match left {
                _ if left < menu => TabPart::Menu,
                _ if left == width - TAB_GAP.len() - CLOSE_MARK.chars().count() => TabPart::Close,
                _ => TabPart::Body,
            };
            return Some(TabHit { index, part });
        }
        left -= width;
    }
    None
}

/// Which view the switcher segment at `column` selects, measured the same way
/// [`Workbench::render_sidebar`] lays them out. The gaps between them are not
/// buttons.
#[cfg(test)]
pub(crate) fn header_at(column: u16, origin: u16) -> Option<SidebarView> {
    let mut left = column.checked_sub(origin)? as usize;
    for view in SidebarView::ALL {
        let width = TAB_GAP.len() + view.title().len();
        if left < width {
            return (left >= TAB_GAP.len()).then_some(view);
        }
        left -= width;
    }
    None
}

/// One answer's width, which is the only description of how
/// [`Workbench::render_confirm`] lays the row out.
fn answer_width(answer: Choice, ask: Ask) -> usize {
    TAB_GAP.len() + answer.label(ask).width()
}

fn answers_width(ask: Ask) -> usize {
    ask.answers()
        .iter()
        .map(|answer| answer_width(*answer, ask))
        .sum()
}

/// Which answer a click at `column` landed on, measured the same way
/// [`Workbench::render_confirm`] lays them out. The gaps between them are not
/// buttons.
pub(crate) fn confirm_at(column: u16, origin: u16, ask: Ask) -> Option<Choice> {
    let mut left = column.checked_sub(origin)? as usize;
    for answer in ask.answers() {
        let width = answer_width(*answer, ask);
        if left < width {
            return (left >= TAB_GAP.len()).then_some(*answer);
        }
        left -= width;
    }
    None
}

/// A control a source control row offers while the pointer is resting on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Control {
    /// Opens the working tree file rather than the diff.
    Open,
    /// Stages or unstages, which is one action read from where the row sits.
    Stage,
    /// Throws the working tree's edits away, which only an unstaged change has
    /// to throw.
    Revert,
    /// Opens the menu of histories the graph can walk.
    Source,
    Fetch,
    Pull,
    Push,
}

/// The controls a row offers, left to right, and the only description of them.
/// `None` asks about the section header. A section that cannot be staged and a
/// commit offer nothing, so nothing can be clicked on them either. Only a file
/// has a working tree copy to open, and only an unstaged row has working tree
/// edits to throw away, at whatever width the row covers.
pub(crate) fn scm_controls(section: Section, row: Option<ScmRow>) -> &'static [Control] {
    if !section.is_changes() {
        return match row {
            None => &GRAPH_CONTROLS,
            Some(_) => &[],
        };
    }
    match row {
        Some(ScmRow::Commit(_)) => &[],
        Some(ScmRow::Change { .. }) if section == Section::Staged => &OPEN_AND_STAGE,
        Some(ScmRow::Change { .. }) => &OPEN_REVERT_AND_STAGE,
        _ if section == Section::Unstaged => &REVERT_AND_STAGE,
        _ => &STAGE_ONLY,
    }
}

/// Which control a click at `column` landed on, measured over the same strip
/// [`scm_controls`] describes: right aligned in `rect`, left of the `trailing`
/// columns the row already keeps for its mark or its count.
pub(crate) fn control_at(
    column: u16,
    rect: Rect,
    trailing: u16,
    controls: &[Control],
) -> Option<Control> {
    let width = CONTROL_WIDTH * controls.len() as u16;
    let origin = rect.right().checked_sub(trailing + width)?;
    let reached = column.checked_sub(origin)? / CONTROL_WIDTH;
    controls.get(reached as usize).copied()
}

/// What a row is showing on its right and which of it the pointer is on. The
/// two travel together because the strip is only painted while the row is
/// hovered, so the answer to one is always wanted with the other.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Strip {
    controls: &'static [Control],
    pointed: Option<Control>,
}

/// The count a section header keeps on its right, which the controls sit left
/// of. Both the painter and [`control_at`]'s caller read it here, so the two
/// cannot disagree about where the strip ends.
fn header_count(count: usize) -> String {
    format!("{count}{COUNT_GAP}")
}

pub(crate) fn header_trailing(count: usize) -> u16 {
    header_count(count).width() as u16
}

/// The columns a body row keeps on its right before the strip begins. Only a
/// change carries a git letter, so a folder's controls reach the margin.
pub(crate) fn row_trailing(row: ScmRow) -> u16 {
    match row {
        ScmRow::Change { .. } | ScmRow::CommitFile { .. } | ScmRow::RangeFile { .. } => {
            CHANGE_TRAILING
        }
        _ => 0,
    }
}

/// The painted strip, in the order [`control_at`] measures it. The one under
/// the pointer is painted in the accent so the row says which button a click
/// would press, not merely that it has buttons.
fn control_spans(staged: bool, strip: Strip, styles: &WorkbenchStyles) -> Vec<Span<'static>> {
    strip
        .controls
        .iter()
        .map(|control| {
            let mark = match control {
                Control::Open => OPEN_MARK,
                Control::Revert => REVERT_MARK,
                Control::Stage if staged => UNSTAGE_MARK,
                Control::Stage => STAGE_MARK,
                Control::Source => SOURCE_MARK,
                Control::Fetch => FETCH_MARK,
                Control::Pull => PULL_MARK,
                Control::Push => PUSH_MARK,
            };
            let style = match strip.pointed == Some(*control) {
                true => styles.accent,
                false => styles.dim,
            };
            Span::styled(format!("{CONTROL_GAP}{mark}{CONTROL_GAP}"), style)
        })
        .collect()
}

/// The columns a strip takes, which is what the row has to keep clear of its
/// own text.
fn control_reserve(strip: Strip) -> usize {
    CONTROL_WIDTH as usize * strip.controls.len()
}

/// Which search button a click at `column` landed on, measured the same way
/// [`toggle_row`] lays them out.
pub(crate) fn toggle_at(column: u16, origin: u16) -> Option<Toggle> {
    let mut left = column.checked_sub(origin)? as usize;
    for (toggle, label) in TOGGLES {
        let width = TAB_GAP.len() + label.len();
        if left < width {
            return (left >= TAB_GAP.len()).then_some(toggle);
        }
        left -= width;
    }
    None
}

/// Where the context menu lands: under and to the right of the cell it was
/// asked for, pulled back inside the frame when it would run off the side, and
/// flipped over that cell when there is no room for it underneath.
fn menu_panel(menu: &Menu, area: Rect) -> Rect {
    let width = (menu.width() as u16 + MENU_PADDING).min(area.width);
    let height = (menu.items().len() as u16 + MENU_CHROME).min(area.height);
    let (column, row) = menu.at();
    let below = row.saturating_add(1);
    Rect {
        x: column.clamp(area.x, area.right().saturating_sub(width)),
        y: match below.saturating_add(height) <= area.bottom() {
            true => below,
            false => row.saturating_sub(height).max(area.y),
        },
        width,
        height,
    }
}

/// Whether `column` is on the sidebar header's button, which sits at the right
/// edge ahead of `context`. Measured from the right the same way
/// [`chrome::status_line`] lays that group out.
pub(crate) fn button_at(column: u16, header: Rect, context: usize, label: &str) -> bool {
    let width = label.width() as u16;
    let trailing = context as u16 + TAB_GAP.len() as u16 + width;
    let Some(start) = header.right().checked_sub(trailing) else {
        return false;
    };
    (start..start + width).contains(&column)
}

/// The hover highlight as a style rather than a whole line, for the header
/// segments that share a row with things that are not buttons.
pub(crate) fn emphasized(base: Style, hovered: bool, styles: &WorkbenchStyles) -> Style {
    match hovered {
        true => base.patch(styles.hover),
        false => base,
    }
}

/// Paints the pointer's own highlight over a row it is resting on, keeping the
/// colours the row already earned rather than replacing them.
pub(crate) fn emphasize(
    line: Line<'static>,
    hovered: bool,
    styles: &WorkbenchStyles,
) -> Line<'static> {
    if !hovered {
        return line;
    }
    let base = line.style.patch(styles.hover);
    let spans: Vec<Span<'static>> = line
        .spans
        .into_iter()
        .map(|span| {
            let style = span.style.patch(styles.hover);
            span.style(style)
        })
        .collect();
    Line::from(spans).style(base)
}

/// Splits a pane into the rows the content gets and the pane the bar is placed
/// against. A pane whose content already fits keeps its full width, so the bar
/// shows up only where it has something to say.
///
/// The second rect is the whole pane rather than the reserved column:
/// `ScrollTrack` paints itself into the last column of whatever it is handed,
/// and it needs the pane to know how far a touch press may stray from the bar
/// before it would land in the pane next door.
pub(crate) fn scroll_column(enabled: bool, area: Rect, total: usize) -> (Rect, Option<Rect>) {
    if !enabled || area.width < SCROLLBAR_MIN_WIDTH || total <= area.height as usize {
        return (area, None);
    }
    let [rows, _] =
        Layout::horizontal([Constraint::Min(1), Constraint::Length(SCROLLBAR_WIDTH)]).areas(area);
    (rows, Some(area))
}

fn overwrite(buf: &mut Surface, at: (u16, u16), symbol: &str, style: Style) {
    if let Some(cell) = buf.cell_mut(at) {
        cell.set_symbol(symbol);
        cell.set_style(style);
    }
}

pub(crate) fn placeholder(buf: &mut Surface, area: Rect, text: &str, style: Style) {
    chrome::render_line(
        buf,
        area,
        Line::from(Span::styled(chrome::fit(text, area.width as usize), style)),
    );
}

pub(crate) fn line_at(area: Rect, offset: usize) -> Rect {
    Rect {
        y: area.y + offset as u16,
        height: 1,
        ..area
    }
}

fn digits(count: usize) -> u16 {
    count.max(1).ilog10() as u16 + 1
}

/// The painted row, and whether its name had to be cut to fit.
fn tree_row(
    row: &TreeRow,
    selected: bool,
    marked: bool,
    styles: &WorkbenchStyles,
    width: u16,
) -> (Line<'static>, bool) {
    let marker = match (row.is_dir(), row.expanded) {
        (true, true) => EXPANDED_MARK,
        (true, false) => COLLAPSED_MARK,
        (false, _) => LEAF_INDENT,
    };
    let style = tree_style(row, selected, styles);

    let mut right = Vec::new();
    if row.agent_touched {
        right.push(Span::styled(
            format!("{TAB_GAP}{AGENT_MARK}"),
            styles.agent_touched,
        ));
    }
    if let Some(mark) = row.git {
        right.push(Span::styled(
            format!("{TAB_GAP}{}", mark.letter()),
            git_style(mark, styles),
        ));
    }
    let reserved: usize = right.iter().map(|span| span.content.width()).sum();
    let guides = indent_guides(row.depth);
    let label = format!("{marker}{}", row.name);
    let budget = (width as usize).saturating_sub(reserved + guides.width() + menu_reserve());
    let left = vec![
        Span::styled(
            format!("{MENU_MARK}{TAB_GAP}"),
            match marked {
                true => styles.accent,
                false => styles.dim,
            },
        ),
        Span::styled(guides, styles.border),
        Span::styled(chrome::fit(&label, budget), style),
    ];
    (
        chrome::status_line(left, right, width, styles.background),
        chrome::overflows(&label, budget),
    )
}

/// The columns every row keeps at its left for the menu handle, which is the
/// only description of where [`tree_row`] puts it. Ahead of the indent guides
/// rather than after them, so the handles line up as one column however deep
/// the rows around them are nested.
fn menu_reserve() -> usize {
    MENU_MARK.chars().count() + TAB_GAP.len()
}

/// Whether a click at `column` landed on that handle. The gap after the mark
/// goes with it, because what the gap would otherwise do is select the row,
/// which the name already does.
pub(crate) fn on_menu_mark(column: u16, origin: u16) -> bool {
    column
        .checked_sub(origin)
        .is_some_and(|left| (left as usize) < menu_reserve())
}

/// A faint rule down every level the row sits under, so a name three folders
/// deep says which one it belongs to without counting spaces.
pub(crate) fn indent_guides(depth: usize) -> String {
    GUIDE.repeat(depth)
}

/// What a row's name is painted in. An ignored path is drawn back before
/// anything else is said about it, because git says nothing about a path it
/// was told to skip, and the cursor still wins so the row it is on stays
/// legible.
fn tree_style(row: &TreeRow, selected: bool, styles: &WorkbenchStyles) -> Style {
    if selected {
        return styles.selected;
    }
    if row.ignored {
        return styles.dim;
    }
    match (row.git, row.is_dir()) {
        (Some(mark), _) => git_style(mark, styles),
        (None, true) => styles.directory,
        (None, false) => styles.text,
    }
}

/// A section's pinned title: the fold marker, the name, what else it has to
/// say, and how many paths or commits are behind it.
fn section_header(
    scm: &Scm,
    section: Section,
    detail: &str,
    selected: bool,
    strip: Strip,
    styles: &WorkbenchStyles,
    width: u16,
) -> Line<'static> {
    let marker = match scm.is_collapsed(section) {
        true => COLLAPSED_MARK,
        false => EXPANDED_MARK,
    };
    let style = match selected {
        true => styles.selected,
        false => styles.title,
    };
    let label = format!("{marker}{}", section.title());
    let count = header_count(scm.count(section));
    let room = (width as usize).saturating_sub(count.width() + control_reserve(strip));
    let label = chrome::fit(&label, room);
    let detail = match detail.is_empty() {
        true => String::new(),
        false => chrome::fit(
            &format!("{DETAIL_GAP}{detail}"),
            room.saturating_sub(label.width()),
        ),
    };
    let left = vec![Span::styled(label, style), Span::styled(detail, styles.dim)];
    let mut right = control_spans(section == Section::Staged, strip, styles);
    right.push(Span::styled(count, styles.dim));
    chrome::status_line(left, right, width, styles.background)
}

/// An explorer section's pinned title: the fold marker and the name.
fn explorer_header(
    title: &str,
    collapsed: bool,
    selected: bool,
    styles: &WorkbenchStyles,
    width: u16,
) -> Line<'static> {
    let marker = match collapsed {
        true => COLLAPSED_MARK,
        false => EXPANDED_MARK,
    };
    let style = match selected {
        true => styles.selected,
        false => styles.title,
    };
    let label = format!("{marker}{title}");
    let left = vec![Span::styled(chrome::fit(&label, width as usize), style)];
    chrome::status_line(left, Vec::new(), width, styles.background)
}

/// The painted row, and the whole name or path of a row whose name was cut.
fn scm_row(
    scm: &Scm,
    section: Section,
    row: ScmRow,
    selected: bool,
    strip: Strip,
    styles: &WorkbenchStyles,
    width: u16,
) -> (Line<'static>, Option<String>) {
    match row {
        ScmRow::Directory(index) => match scm.dir(section, index) {
            Some(dir) => {
                let (line, cut) = directory_row(
                    dir,
                    selected,
                    section == Section::Staged,
                    strip,
                    styles,
                    width,
                );
                (line, cut.then(|| dir.label.clone()))
            }
            None => (Line::default(), None),
        },
        ScmRow::Change { index, depth } => match scm.change(index) {
            Some(change) => {
                let (line, cut) =
                    change_row(change, depth, scm.is_flat(), selected, strip, styles, width);
                (line, cut.then(|| change.relative.clone()))
            }
            None => (Line::default(), None),
        },
        ScmRow::Commit(index) => (
            commit_row(
                scm.history(),
                index,
                scm.is_expanded(index),
                selected,
                styles,
                width,
            ),
            None,
        ),
        ScmRow::Marker(index) => (
            marker_row(
                scm.history(),
                index,
                scm.is_range_expanded(index),
                selected,
                styles,
                width,
            ),
            None,
        ),
        ScmRow::CommitFile {
            commit,
            index,
            depth,
        } => file_row(
            scm.commit_file(commit, index),
            depth,
            scm,
            selected,
            styles,
            width,
        ),
        ScmRow::RangeFile {
            marker,
            index,
            depth,
        } => file_row(
            scm.range_file(marker, index),
            depth,
            scm,
            selected,
            styles,
            width,
        ),
        ScmRow::Note(text) => (note_row(text, styles, width), None),
        ScmRow::CutShort(listed) => (note_row(&cut_short(listed), styles, width), None),
    }
}

/// A path under a commit or an incoming or outgoing row.
fn file_row(
    file: Option<&CommitPath>,
    depth: usize,
    scm: &Scm,
    selected: bool,
    styles: &WorkbenchStyles,
    width: u16,
) -> (Line<'static>, Option<String>) {
    match file {
        Some(file) => {
            let (line, cut) = commit_file_row(file, depth, scm.is_flat(), selected, styles, width);
            (line, cut.then(|| file.relative.clone()))
        }
        None => (Line::default(), None),
    }
}

/// `line` drawn after `lanes`, keeping the line's own background.
fn behind(lanes: Vec<Span<'static>>, line: Line<'static>) -> Line<'static> {
    let style = line.style;
    let mut spans = lanes;
    spans.extend(line.spans);
    Line::from(spans).style(style)
}

fn directory_row(
    dir: &Dir,
    selected: bool,
    staged: bool,
    strip: Strip,
    styles: &WorkbenchStyles,
    width: u16,
) -> (Line<'static>, bool) {
    let marker = match dir.expanded {
        true => EXPANDED_MARK,
        false => COLLAPSED_MARK,
    };
    let style = match selected {
        true => styles.selected,
        false => styles.directory,
    };
    let label = format!(
        "{:indent$}{marker}{}",
        "",
        dir.label,
        indent = dir.depth * DEPTH_INDENT
    );
    let budget = (width as usize).saturating_sub(control_reserve(strip));
    let cut = chrome::overflows(&label, budget);
    if strip.controls.is_empty() {
        let line = Line::from(Span::styled(chrome::fit(&label, budget), style));
        return (line.style(styles.background), cut);
    }
    let left = vec![Span::styled(chrome::fit(&label, budget), style)];
    let right = control_spans(staged, strip, styles);
    (
        chrome::status_line(left, right, width, styles.background),
        cut,
    )
}

/// The path, and its git letter on the right. Tree mode indents and shows only
/// the filename; flat mode keeps the whole path and cuts it from the left,
/// which is the end that names the file.
fn change_row(
    change: &Change,
    depth: usize,
    flat: bool,
    selected: bool,
    strip: Strip,
    styles: &WorkbenchStyles,
    width: u16,
) -> (Line<'static>, bool) {
    let style = match selected {
        true => styles.selected,
        false => styles.text,
    };
    let mut right = control_spans(change.staged, strip, styles);
    right.push(Span::styled(
        format!("{CONTROL_GAP}{}", change.mark.letter()),
        git_style(change.mark, styles),
    ));
    let budget = (width as usize).saturating_sub(CHANGE_TRAILING as usize + control_reserve(strip));
    let (label, cut) = match flat {
        true => {
            let label = format!("{LEAF_INDENT}{}", change.relative);
            (
                chrome::fit_end(&label, budget),
                chrome::overflows(&label, budget),
            )
        }
        false => {
            let name = change
                .relative
                .rsplit(SEPARATOR)
                .next()
                .unwrap_or(&change.relative);
            let label = format!(
                "{:indent$}{LEAF_INDENT}{name}",
                "",
                indent = depth * DEPTH_INDENT
            );
            (
                chrome::fit(&label, budget),
                chrome::overflows(&label, budget),
            )
        }
    };
    let mut left = vec![Span::styled(label, style)];
    left.extend(renamed_from(
        change.from.as_deref(),
        &left,
        budget,
        selected,
        styles,
    ));
    (
        chrome::status_line(left, right, width, styles.background),
        cut,
    )
}

/// Where a renamed file came from, dimmed after its name in whatever of
/// `budget` the name left.
fn renamed_from(
    from: Option<&str>,
    name: &[Span<'static>],
    budget: usize,
    selected: bool,
    styles: &WorkbenchStyles,
) -> Option<Span<'static>> {
    let style = match selected {
        true => styles.selected,
        false => styles.dim,
    };
    let room = budget.saturating_sub(chrome::spans_width(name));
    from.map(|from| Span::styled(chrome::fit(&format!("{RENAMED_FROM}{from}"), room), style))
}

/// Author on the right; lanes, fold marker, hash, summary and ref badges on
/// the left, so a narrow sidebar drops the author rather than the line that
/// identifies the commit. The marker says the row opens into what the commit
/// changed.
fn commit_row(
    history: &History,
    index: usize,
    expanded: bool,
    selected: bool,
    styles: &WorkbenchStyles,
    width: u16,
) -> Line<'static> {
    let (Some(commit), Some(row)) = (history.commits().get(index), history.node(index)) else {
        return Line::default();
    };
    let style = match selected {
        true => styles.selected,
        false => styles.text,
    };
    let fold = match expanded {
        true => EXPANDED_MARK,
        false => COLLAPSED_MARK,
    };
    let body = match commit.body.is_some() {
        true => BODY_MARK,
        false => "",
    };
    let mut left = graph_lanes(
        history,
        &graph::strokes(row),
        Some(row.column),
        styles,
        width,
    );
    let id = graph::short_id(&commit.id);
    let room = (width as usize).saturating_sub(
        chrome::spans_width(&left) + fold.width() + id.width() + SUMMARY_GAP.len() + body.width(),
    );
    let badge_room = room
        .saturating_sub(commit.summary.width())
        .max(room / BADGE_SHARE);
    let badges = ref_badges(history.refs(index), badge_room, styles);
    let summary = chrome::fit(
        &commit.summary,
        room.saturating_sub(chrome::spans_width(&badges)),
    );
    left.extend([
        Span::styled(fold, styles.dim),
        Span::styled(id.to_owned(), styles.accent),
        Span::styled(format!("{SUMMARY_GAP}{summary}"), style),
        Span::styled(body, styles.dim),
    ]);
    left.extend(badges);
    let right = vec![Span::styled(commit.author.clone(), styles.dim)];
    chrome::status_line(left, right, width, styles.background)
}

/// The refs pointing at a commit as badges within `room` columns, the
/// checked-out branch picked out from the rest, and those left without room
/// counted at the end.
fn ref_badges(refs: &[Ref], room: usize, styles: &WorkbenchStyles) -> Vec<Span<'static>> {
    let more = |hidden: usize| format!("{SUMMARY_GAP}{MORE_REFS}{hidden}");
    let mut spans = Vec::new();
    let mut used = 0;
    for (shown, reference) in refs.iter().enumerate() {
        let badge = format!("{SUMMARY_GAP}{BADGE_OPEN}{}{BADGE_CLOSE}", reference.name);
        let after = match refs.len() - shown - 1 {
            0 => 0,
            hidden => more(hidden).width(),
        };
        if used + badge.width() + after > room {
            let rest = more(refs.len() - shown);
            if used + rest.width() <= room {
                spans.push(Span::styled(rest, styles.dim));
            }
            break;
        }
        used += badge.width();
        let style = match reference.kind {
            RefKind::Head => styles.accent.add_modifier(Modifier::BOLD),
            _ => styles.dim,
        };
        spans.push(Span::styled(badge, style));
    }
    spans
}

/// The row standing for what the upstream has that the branch lacks, or the
/// other way round.
fn marker_row(
    history: &History,
    index: usize,
    expanded: bool,
    selected: bool,
    styles: &WorkbenchStyles,
    width: u16,
) -> Line<'static> {
    let Some(row) = history.rows().get(index) else {
        return Line::default();
    };
    let fold = match expanded {
        true => EXPANDED_MARK,
        false => COLLAPSED_MARK,
    };
    let label = match (row.kind, history.upstream()) {
        (RowKind::Incoming, Some(upstream)) => format!("{fold}{INCOMING_LABEL} ({upstream})"),
        (RowKind::Incoming, None) => format!("{fold}{INCOMING_LABEL}"),
        _ => format!("{fold}{OUTGOING_LABEL}"),
    };
    let style = match selected {
        true => styles.selected,
        false => styles.dim,
    };
    let mut left = graph_lanes(
        history,
        &graph::strokes(row),
        Some(row.column),
        styles,
        width,
    );
    let room = (width as usize).saturating_sub(chrome::spans_width(&left));
    left.push(Span::styled(chrome::fit(&label, room), style));
    chrome::status_line(left, Vec::new(), width, styles.background)
}

/// The lanes leaving graph row `owner`, carried down beside a row listed under
/// it.
fn under_lanes(
    history: &History,
    owner: Option<&GraphRow>,
    styles: &WorkbenchStyles,
    width: u16,
) -> Vec<Span<'static>> {
    let cells = owner.map(graph::under).unwrap_or_default();
    graph_lanes(history, &cells, None, styles, width)
}

/// The graph column as spans, as many lanes wide as the widest loaded row so
/// the summaries line up. Past a third of the row the lanes fold: the last
/// slot stands for every lane from it rightwards, showing the node when it
/// sits out there and an ellipsis when only lines do.
fn graph_lanes(
    history: &History,
    cells: &[Option<Stroke>],
    column: Option<usize>,
    styles: &WorkbenchStyles,
    width: u16,
) -> Vec<Span<'static>> {
    let cap = (usize::from(width) / GRAPH_SHARE / LANE_WIDTH).max(1);
    let folded = history.max_lanes() > cap;
    let slots = history.max_lanes().min(cap);
    let shown = (slots - usize::from(folded)) * LANE_WIDTH;
    let blank = (' ', styles.dim);
    let paint = |cell: Option<&Option<Stroke>>| match cell {
        Some(Some(stroke)) => (stroke.glyph, styles.lane(stroke.color)),
        _ => blank,
    };
    let mut painted: Vec<(char, Style)> = (0..shown).map(|at| paint(cells.get(at))).collect();
    if folded {
        let hidden = cells.get(shown..).unwrap_or_default();
        let node = column
            .map(|column| column * LANE_WIDTH)
            .filter(|at| *at >= shown)
            .map(|at| paint(cells.get(at)));
        painted.push(match node {
            Some(node) => node,
            None if hidden.iter().any(Option::is_some) => (chrome::ELLIPSIS, styles.dim),
            None => blank,
        });
        painted.push(blank);
    }
    painted
        .chunk_by(|before, after| before.1 == after.1)
        .map(|run| {
            let text: String = run.iter().map(|(glyph, _)| glyph).collect();
            Span::styled(text, run[0].1)
        })
        .collect()
}

/// One path an expanded commit touched, drawn like a change row but without a
/// control strip: nothing in the graph can be staged.
fn commit_file_row(
    file: &CommitPath,
    depth: usize,
    flat: bool,
    selected: bool,
    styles: &WorkbenchStyles,
    width: u16,
) -> (Line<'static>, bool) {
    let style = match selected {
        true => styles.selected,
        false => styles.text,
    };
    let right = vec![Span::styled(
        format!("{CONTROL_GAP}{}", file.mark.letter()),
        git_style(file.mark, styles),
    )];
    let budget = (width as usize).saturating_sub(CHANGE_TRAILING as usize);
    let (label, cut) = match flat {
        true => (
            chrome::fit_end(&file.relative, budget),
            chrome::overflows(&file.relative, budget),
        ),
        false => {
            let name = file
                .relative
                .rsplit(SEPARATOR)
                .next()
                .unwrap_or(&file.relative);
            let label = format!(
                "{:indent$}{LEAF_INDENT}{name}",
                "",
                indent = depth * DEPTH_INDENT
            );
            (
                chrome::fit(&label, budget),
                chrome::overflows(&label, budget),
            )
        }
    };
    let mut left = vec![Span::styled(label, style)];
    left.extend(renamed_from(
        file.from.as_deref(),
        &left,
        budget,
        selected,
        styles,
    ));
    (
        chrome::status_line(left, right, width, styles.background),
        cut,
    )
}

/// What an expanded commit says instead of a path, when it has none to list.
fn note_row(text: &str, styles: &WorkbenchStyles, width: u16) -> Line<'static> {
    let label = format!("{LEAF_INDENT}{text}");
    Line::from(Span::styled(
        chrome::fit(&label, width as usize),
        styles.dim,
    ))
    .style(styles.background)
}

/// What the change sections say under a status cut short after `listed` changes.
pub(crate) fn cut_short(listed: usize) -> String {
    format!("First {} changes shown", grouped_digits(listed))
}

/// `value` with its digits grouped in threes, as `10,000`.
fn grouped_digits(value: usize) -> String {
    let digits = value.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / DIGIT_GROUP);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(DIGIT_GROUP) {
            grouped.push(DIGIT_SEPARATOR);
        }
        grouped.push(digit);
    }
    grouped
}

fn field_row(
    label: &'static str,
    field: &TextField,
    focused: bool,
    styles: &WorkbenchStyles,
    width: u16,
) -> Line<'static> {
    let label = Span::styled(label, if focused { styles.accent } else { styles.dim });
    labelled_field(label, field, focused, styles, usize::from(width))
}

/// `label`, then `field` panned into whatever of `width` columns the label
/// leaves it.
pub(crate) fn labelled_field(
    label: Span<'static>,
    field: &TextField,
    focused: bool,
    styles: &WorkbenchStyles,
    width: usize,
) -> Line<'static> {
    let room = width.saturating_sub(label.width());
    let mut spans = vec![label];
    spans.extend(
        field
            .paint(room, &styles.field(), focused, NO_PLACEHOLDER)
            .spans,
    );
    Line::from(spans)
}

fn toggle_row(
    search: &Search,
    pointed: Option<Toggle>,
    styles: &WorkbenchStyles,
    width: u16,
) -> Line<'static> {
    let left = TOGGLES
        .into_iter()
        .flat_map(|(toggle, label)| {
            let on = match toggle {
                Toggle::Case => search.case_sensitive(),
                Toggle::Word => search.whole_word(),
                Toggle::Regex => search.regex(),
            };
            let mut style = if on { styles.selected } else { styles.dim };
            if pointed == Some(toggle) && !on {
                style = style.patch(styles.hover);
            }
            [
                Span::styled(TAB_GAP, styles.background),
                Span::styled(label, style),
            ]
        })
        .collect();

    let (hits, files) = search.counts();
    let summary = match (search.is_running(), search.has_results()) {
        (true, _) => SEARCHING.to_owned(),
        (false, true) => {
            let truncated = if search.truncated() { TRUNCATED } else { "" };
            format!("{hits} in {files}{truncated}")
        }
        (false, false) => String::new(),
    };
    chrome::status_line(
        left,
        vec![Span::styled(summary, styles.dim)],
        width,
        styles.background,
    )
}

/// The painted row, and the whole path of a file row whose path was cut.
fn search_row(
    search: &Search,
    row: SearchRow,
    root: &WorkbenchPath,
    selected: bool,
    styles: &WorkbenchStyles,
    width: u16,
) -> (Line<'static>, Option<String>) {
    match row {
        SearchRow::File(index) => match search.file(index) {
            Some(path) => {
                let shown = path.display_relative(root);
                let line = Line::from(Span::styled(
                    chrome::fit_end(&shown, width as usize),
                    if selected {
                        styles.selected
                    } else {
                        styles.directory
                    },
                ));
                (
                    line,
                    chrome::overflows(&shown, width as usize).then_some(shown),
                )
            }
            None => (Line::default(), None),
        },
        SearchRow::Hit(index) => match search.hit(index) {
            Some(hit) => (hit_row(hit, selected, styles, width), None),
            None => (Line::default(), None),
        },
    }
}

/// The line number, then the matching text with the match itself picked out, so
/// the eye lands on the same thing the cursor would.
fn hit_row(hit: &Hit, selected: bool, styles: &WorkbenchStyles, width: u16) -> Line<'static> {
    let (style, matched) = match selected {
        true => (styles.selected, styles.match_highlight_selected),
        false => (styles.text, styles.match_highlight),
    };
    let number = format!("{LEAF_INDENT}{}{SUMMARY_GAP}", hit.line);
    let budget = (width as usize).saturating_sub(number.chars().count());
    let text: Vec<char> = hit.text.chars().collect();
    let (start, end) = (hit.range.0.min(text.len()), hit.range.1.min(text.len()));

    let mut spans = vec![Span::styled(number, styles.gutter)];
    for (slice, painted) in [
        (&text[..start], style),
        (&text[start..end], matched),
        (&text[end..], style),
    ] {
        if !slice.is_empty() {
            spans.push(Span::styled(slice.iter().collect::<String>(), painted));
        }
    }
    truncate(spans, budget)
}

/// Cuts a painted row to the pane's width without losing the styling of the
/// spans that survive.
pub(crate) fn truncate(spans: Vec<Span<'static>>, budget: usize) -> Line<'static> {
    let mut used = 0;
    let mut kept = Vec::with_capacity(spans.len());
    for span in spans {
        if used >= budget {
            break;
        }
        let fitted = chrome::fit(&span.content, budget - used);
        used += UnicodeWidthStr::width(fitted.as_str());
        kept.push(Span::styled(fitted, span.style));
    }
    Line::from(kept)
}

fn git_style(mark: GitMark, styles: &WorkbenchStyles) -> Style {
    match mark {
        GitMark::Modified | GitMark::Renamed => styles.git_modified,
        GitMark::Added => styles.git_added,
        GitMark::Deleted => styles.git_deleted,
        GitMark::Untracked => styles.git_untracked,
        GitMark::Conflicted => styles.git_conflicted,
    }
}

/// Where [`paint_tab`] put a tab's text, and what its bar needs to follow it.
pub(crate) struct TabBody {
    pub(crate) text: Rect,
    pub(crate) bar: Option<Rect>,
    pub(crate) first: usize,
    pub(crate) lines: usize,
}

/// A tab's rows in view beside their gutter, numbered, banded and coloured the
/// way the editor shows every tab, so a diff painted anywhere else reads the
/// same as one opened from source control.
pub(crate) fn paint_tab(
    buf: &mut Surface,
    area: Rect,
    tab: &mut Tab,
    styles: &WorkbenchStyles,
    focused: bool,
    wrap: bool,
    scrollbars: bool,
) -> TabBody {
    let lines = tab.buffer.line_count();
    let columns = tab
        .diff_rows()
        .map(|rows| DiffColumns::for_pane(rows, area.width));
    let gutter = columns.map_or_else(|| digits(lines) + GUTTER_GAP, DiffColumns::width);
    let [numbers, text] =
        Layout::horizontal([Constraint::Length(gutter), Constraint::Min(1)]).areas(area);
    // Taken off the text rather than the gutter, and taken from the rect the
    // cursor is placed against too, so a caret at the right margin cannot end
    // up underneath the bar.
    let (text, bar) = scroll_column(scrollbars, text, lines);

    // Wrapping makes a row a slice of a line rather than a whole one, but the
    // highlighter and the scrollbar still count in buffer lines, so both ends
    // of the window are taken back to the lines they fall on.
    let rows = tab.visible_rows(text.height as usize, text.width as usize, wrap);
    let first = rows.first().map_or(0, |row| row.line);
    let last = rows.last().map_or(0, |row| row.line + 1);
    tab.highlight(first, last);
    let tab = &*tab;
    for (offset, row) in rows.iter().enumerate() {
        chrome::render_line(
            buf,
            line_at(numbers, offset),
            gutter_row(tab, *row, styles, focused, gutter, columns),
        );
        chrome::render_line(
            buf,
            line_at(text, offset),
            text_row(
                tab,
                row.line,
                tab.colours(row.line, first, last),
                styles,
                focused,
                (row.start, row.span),
            ),
        );
    }
    TabBody {
        text,
        bar,
        first,
        lines,
    }
}

/// The line number, or the blank that stands in its place where a wrapped line
/// carries on. Both are the same width in the same style, so a continuation
/// reads as part of the line above rather than as a line of its own.
///
/// A diff tab numbers the file rather than the rendered column, and says with a
/// marker which side each number belongs to. Given the room it shows both
/// sides, the way a side-by-side diff does.
fn gutter_row(
    tab: &Tab,
    row: VisualRow,
    styles: &WorkbenchStyles,
    focused: bool,
    width: u16,
    columns: Option<DiffColumns>,
) -> Line<'static> {
    let on_cursor = focused && tab.buffer.cursor().line == row.line;
    let diff = tab.diff_rows().and_then(|rows| rows.get(row.line));
    let style = match (on_cursor, diff.is_some()) {
        (true, _) => styles.text,
        (false, true) => styles.diff_line_nr,
        (false, false) => styles.gutter,
    };
    let text = match (diff, columns) {
        (Some(diff), Some(columns)) if row.index == 0 => diff_gutter(diff, columns),
        (Some(_), _) => " ".repeat(width as usize),
        _ => {
            let number = match row.index {
                0 => (row.line + 1).to_string(),
                _ => String::new(),
            };
            let gap = GUTTER_GAP as usize;
            format!("{number:>inner$}{:gap$}", "", inner = width as usize - gap)
        }
    };
    Line::from(Span::styled(text, style))
}

/// How a diff tab spends its gutter. Two columns of numbers say which line each
/// side of a change sits on, the way a side-by-side diff does, but they cost
/// the code the room to read; a narrow pane gets one column and leans on the
/// marker to say which side the number belongs to.
#[derive(Clone, Copy)]
enum DiffColumns {
    Both(u16),
    One(u16),
}

impl DiffColumns {
    fn for_pane(rows: &[DiffRow], pane: u16) -> Self {
        let widest = |pick: fn(&DiffRow) -> Option<usize>| {
            digits(rows.iter().filter_map(pick).max().unwrap_or(1))
        };
        let inner = widest(|row| row.before).max(widest(|row| row.after));
        let both = Self::Both(inner);
        match pane.saturating_sub(both.width()) >= MIN_CODE_COLUMNS {
            true => both,
            false => Self::One(inner),
        }
    }

    fn width(self) -> u16 {
        match self {
            Self::Both(inner) => inner * 2 + 3 + GUTTER_GAP,
            Self::One(inner) => inner + 2 + GUTTER_GAP,
        }
    }
}

fn diff_gutter(row: &DiffRow, columns: DiffColumns) -> String {
    let mark = match row.kind {
        _ if row.moved_line => MARK_MOVED,
        DiffKind::Added => MARK_ADDED,
        DiffKind::Removed => MARK_REMOVED,
        DiffKind::Reindented | DiffKind::Folded => MARK_REINDENTED,
        DiffKind::Context | DiffKind::Header => MARK_UNCHANGED,
    };
    let number = |line: Option<usize>, width: u16| match line {
        Some(line) => format!("{line:>width$}", width = width as usize),
        None => " ".repeat(width as usize),
    };
    let body = match columns {
        DiffColumns::Both(inner) => format!(
            "{} {} {mark}",
            number(row.before, inner),
            number(row.after, inner)
        ),
        DiffColumns::One(inner) => format!("{} {mark}", number(row.before.or(row.after), inner)),
    };
    let gap = GUTTER_GAP as usize;
    format!("{body}{:gap$}", "")
}

/// The base colour of a row, its syntax segments and everything painted over
/// them: find matches first, then the selection, then the cursor on top.
fn text_row(
    tab: &Tab,
    line: usize,
    segments: Option<&[StyledSegment]>,
    styles: &WorkbenchStyles,
    focused: bool,
    window: (usize, usize),
) -> Line<'static> {
    let diff = tab.diff_rows().and_then(|rows| rows.get(line));
    let moved = diff.is_some_and(|row| row.moved_line);
    let (base, fill) = match diff.map(|row| row.kind) {
        _ if moved => (styles.diff_moved, Some(styles.diff_moved)),
        Some(DiffKind::Added | DiffKind::Reindented) => (styles.diff_new, Some(styles.diff_new)),
        Some(DiffKind::Removed) => (styles.diff_old, Some(styles.diff_old)),
        Some(DiffKind::Header) => (styles.title, None),
        Some(DiffKind::Folded) => (styles.dim, None),
        _ => (styles.text, None),
    };

    // Emphasis goes down first so a find match and the selection still paint
    // over it: what the reader asked to see outranks what the diff points at.
    let mut overlays: Vec<(Range<usize>, Style)> = diff
        .into_iter()
        .flat_map(|row| row.moved.iter().cloned())
        .map(|range| (range, styles.diff_moved))
        .collect();
    overlays.extend(
        diff.into_iter()
            .flat_map(|row| row.emphasis.iter().cloned())
            .map(|range| {
                (
                    range,
                    match diff.map(|row| row.kind) {
                        Some(DiffKind::Removed) => styles.diff_old_emphasis,
                        _ => styles.diff_new_emphasis,
                    },
                )
            }),
    );
    let current = tab.find.current();
    for found in tab.find.on_line(line) {
        let style = match Some(*found) == current {
            true => styles.current_match,
            false => styles.match_highlight,
        };
        overlays.push((found.start..found.end, style));
    }
    if let Some((from, to)) = tab.buffer.selection()
        && (from.line..=to.line).contains(&line)
    {
        let start = if line == from.line { from.col } else { 0 };
        let end = match line == to.line {
            true => to.col,
            false => tab.buffer.line(line).chars().count() + 1,
        };
        overlays.push((start..end, styles.selection));
    }
    let cursor = tab.buffer.cursor();
    if focused && cursor.line == line {
        overlays.push((cursor.col..cursor.col + 1, styles.cursor));
    }

    let note = diff.and_then(|row| row.counterpart.as_ref().map(ToString::to_string));
    render::Row {
        text: tab.buffer.line(line),
        segments,
        base,
        fill,
        overlays: &overlays,
        note: note.as_deref().map(|note| (note, base.patch(styles.dim))),
    }
    .paint(window.0, window.1)
}

fn status_left(
    tab: &Tab,
    path: &str,
    styles: &WorkbenchStyles,
    width: usize,
) -> Vec<Span<'static>> {
    let note = tab.diff_status().map(|status| {
        let note = match status {
            DiffStatus::Pending => SYNTAX_PENDING.to_owned(),
            DiffStatus::LineDiff(reason) => format!("{LINE_DIFF}{reason}"),
        };
        chrome::fit(&note, width)
    });
    let room = note
        .as_ref()
        .map_or(0, |note| HINT_GAP.width() + note.width());
    let mut spans = Vec::new();
    if tab.is_dirty() {
        spans.push(Span::styled(DIRTY_MARK, styles.accent));
    }
    spans.push(Span::styled(
        chrome::fit_end(path, width.saturating_sub(room)),
        styles.dim,
    ));
    if let Some(note) = note {
        spans.push(Span::styled(HINT_GAP, styles.dim));
        spans.push(Span::styled(note, styles.dim));
    }
    if tab.conflict {
        spans.push(Span::styled(HINT_GAP, styles.dim));
        spans.push(Span::styled(CONFLICT_NOTICE, styles.error));
    }
    spans
}

/// The spans `offered` is drawn from, each behind the gap that parts it from
/// whatever comes before. The hint at `lit` is lit whole, key and description
/// together. The gap belongs to neither neighbour, so it never is.
pub(crate) fn hints(
    offered: &[Hint],
    lit: Option<usize>,
    styles: &WorkbenchStyles,
) -> Vec<Span<'static>> {
    let mut spans = Vec::with_capacity(offered.len() * 3);
    for (index, (bind, description)) in offered.iter().enumerate() {
        let hovered = lit == Some(index);
        spans.push(Span::styled(HINT_GAP, styles.dim));
        spans.push(Span::styled(
            bind.label,
            emphasized(styles.accent, hovered, styles),
        ));
        spans.push(Span::styled(
            format!("{HINT_KEY_GAP}{description}"),
            emphasized(styles.dim, hovered, styles),
        ));
    }
    spans
}

/// The columns a hint's own glyphs take once [`hints`] draws it: the key,
/// then the description, without the gap in front.
fn hint_width((bind, description): &Hint) -> u16 {
    (bind.label.width() + HINT_KEY_GAP.width() + description.width()) as u16
}

/// Where each of `offered` lands when [`hints`] ends a row at the right edge
/// of `area`, which is where [`chrome::status_line`] lays a right group out.
/// A rect covers a hint's own glyphs and not the gap in front of it, so the
/// pointer reaches a hint only once it is over one.
fn hint_rects(offered: &[Hint], area: Rect) -> Vec<Rect> {
    let gap = HINT_GAP.width() as u16;
    let total: u16 = offered.iter().map(|hint| gap + hint_width(hint)).sum();
    let mut x = area.right().saturating_sub(total);
    let mut rects = Vec::with_capacity(offered.len());
    for hint in offered {
        let rect = Rect::new(x.saturating_add(gap), area.y, hint_width(hint), area.height);
        x = rect.right();
        rects.push(rect);
    }
    rects
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use test_case::test_case;

    use ratatui::layout::Rect;

    use super::menu_panel;
    use super::{
        CHANGE_TRAILING, COLLAPSED_MARK, CommitPath, Control, DiffColumns, DiffKind, DiffRow,
        EXPANDED_MARK, Editor, Focus, GOTO_HINTS, GitMark, History, Line, MARK_MOVED, MENU_MARK,
        MIN_CODE_COLUMNS, Modifier, Ref, RefKind, ScmRow, Section, SidebarView, Style, Surface,
        Tab, TabHit, TabPart, Toggle, TreeRow, Workbench, WorkbenchStyles, behind, chrome,
        commit_file_row, commit_row, control_at, diff_gutter, header_at, hint_rects, hints, keys,
        marker_row, on_menu_mark, paint_tab, ref_badges, scm_controls, scroll_column, tab_at,
        toggle_at, tree_row, tree_style, under_lanes, visible_range,
    };
    use crate::fs::backend::WorkbenchPath;
    use crate::fs::tree::EntryKind;
    use crate::menu::{Menu, RowOffer};
    use crate::scm::Scm;
    use crate::scm::backend::Snapshot;
    use crate::scm::diff::unified;
    use crate::scm::repo::{Commit, GraphPage, HistoryCommit, HistoryPage, Upstream};
    use caudra_diff::Counterpart;
    use caudra_files::scm::graph::{GraphCommit, GraphContext, layout};
    use caudra_workspace::{
        ResourceId, ScmCommit, ScmRef, ScmRefKind, ScmRepository, ScmRepositoryRevisions,
        ScmRevision, ScmUpstream, WorkspacePath,
    };

    const WRONG_TAB: &str = "the column does not fall on the tab the strip painted there";
    const WRONG_CONTROL: &str = "the column does not fall on the control the row painted there";
    const WRONG_STRIP: &str = "the strip is not showing the tabs it has room for";
    const WRONG_BAR: &str = "the pane gave up the wrong amount of room to its scrollbar";
    const WRONG_VIEW: &str = "the column does not fall on the view the header painted there";
    const WRONG_TOGGLE: &str = "the column does not fall on the button the row painted there";
    const WRONG_HINT: &str = "the status bar is not offering what the focused pane needs most";
    const WRONG_HINT_RECT: &str = "a hint's rect is not over the glyphs the row painted for it";
    /// What each of [`GOTO_HINTS`] reads once painted.
    const GOTO_PAINTED: [&str; 2] = ["Enter go", "Esc cancel"];
    const WRONG_PAINT: &str = "the row is not painted the way its standing asks for";
    const WRONG_GUIDES: &str = "the rules down the indent are not drawn as chrome";
    const WRONG_HANDLE: &str = "the handle on the menu is not drawn back the way chrome is";
    const HANDLE_MISPLACED: &str =
        "the column the row paints the handle on is not the one a press reaches";
    const PANEL_MISPLACED: &str = "the panel is not where the cell it was asked for puts it";
    const PANEL_OFF_FRAME: &str = "the panel ran off the frame it was given";
    const TREE_NAME: &str = "a.rs";
    const TREE_WIDTH: u16 = 40;
    const COMMIT_ID: &str = "abc1234";
    const FULL_ID: &str = "0123456789abcdef0123456789abcdef01234567";
    const SHORT_ID: usize = 7;
    const WRONG_ID: &str = "a row shows a short id while the log keeps the whole one";
    const COMMIT_SUMMARY: &str = "did a thing";
    const COMMIT_AUTHOR: &str = "Tester";
    const UPSTREAM: &str = "origin/main";
    const GRAPH_WIDTH: u16 = 48;
    /// The sidebar at its narrowest, which leaves the graph two lanes.
    const NARROW_GRAPH_WIDTH: u16 = 16;
    /// Exactly the width of every badge in [`ref_badges_truncate_into_a_count`].
    const BADGE_ROOM_ALL: usize = 28;
    const BADGE_ROOM_ONE: usize = 20;
    const BADGE_ROOM_COUNT: usize = 4;
    const WRONG_LANES: &str = "the graph column does not draw the lanes the layout describes";
    const WRONG_BADGE: &str = "the checked-out branch's badge is not picked out from the rest";
    const SAMPLE_WIDTH: u16 = 40;
    const SAMPLE_SUMMARIES: [&str; 5] = [
        "add the graph",
        "fix the remote",
        "merge topic",
        "topic work",
        "first",
    ];
    const SAMPLE: [&str; 7] = [
        "\u{25cc}   \u{25b8} \u{2191} Outgoing changes",
        "\u{25c6}   \u{25b8} f1 add the graph [main]     Tester",
        "\u{2502} \u{25cf} \u{25b8} u1 fix the remote [origin/main]",
        "\u{2502} \u{25cc} \u{25b8} \u{2193} Incoming changes (origin/main)",
        "\u{25c9}\u{2500}\u{2524} \u{25b8} m1 merge topic [v1.0] [topic]",
        "\u{2502} \u{25cf} \u{25b8} t1 topic work               Tester",
        "\u{25cf}\u{2500}\u{256f} \u{25b8} b1 first                    Tester",
    ];
    /// Room for the longest menu either target builds, with edges close enough
    /// to reach. Away from the origin, so a clamp that forgets where the frame
    /// starts is caught.
    const FRAME: Rect = Rect {
        x: 3,
        y: 2,
        width: 40,
        height: 20,
    };

    /// Wide enough for every tab the cases open, so only the ones that ask for
    /// a narrow strip have to say so.
    fn strip(x: u16) -> Rect {
        Rect::new(x, 0, 80, 1)
    }

    const GUTTER_SIDES: &str = "a diff gutter names the file's lines, not the column's";
    const GUTTER_ROOM: &str = "a gutter must not grow past the room the pane has for code";

    fn numbered(before: Option<usize>, after: Option<usize>, kind: DiffKind) -> DiffRow {
        DiffRow {
            before,
            after,
            kind,
            ..DiffRow::default()
        }
    }

    #[test_case(Some(9), Some(12), DiffKind::Context, "  9  12   " ; "context numbers both")]
    #[test_case(Some(9), None, DiffKind::Removed, "  9     - " ; "a removal numbers the before side")]
    #[test_case(None, Some(12), DiffKind::Added, "     12 + " ; "an addition numbers the after side")]
    #[test_case(Some(9), Some(12), DiffKind::Reindented, "  9  12 ~ " ; "a reindent is neither")]
    fn a_wide_diff_gutter_numbers_both_sides(
        before: Option<usize>,
        after: Option<usize>,
        kind: DiffKind,
        expected: &str,
    ) {
        let rows = [numbered(Some(999), Some(12), DiffKind::Context)];
        let columns = DiffColumns::for_pane(&rows, 120);

        assert_eq!(
            diff_gutter(&numbered(before, after, kind), columns),
            expected,
            "{GUTTER_SIDES}"
        );
    }

    #[test_case(120, "  9 - " ; "a wide pane still fits one column when both would not")]
    #[test_case(40, "  9 - " ; "a narrow pane spends its columns on the code")]
    fn a_narrow_diff_gutter_numbers_the_side_the_marker_names(pane: u16, expected: &str) {
        let rows = [numbered(Some(999), Some(999), DiffKind::Context)];
        let columns = DiffColumns::for_pane(&rows, pane);
        let painted = diff_gutter(&numbered(Some(9), None, DiffKind::Removed), columns);

        assert!(
            columns.width() + MIN_CODE_COLUMNS <= pane || matches!(columns, DiffColumns::One(_)),
            "{GUTTER_ROOM}"
        );
        assert_eq!(painted.len(), columns.width() as usize, "{GUTTER_ROOM}");
        if pane < 60 {
            assert_eq!(painted, expected, "{GUTTER_SIDES}");
        }
    }

    const MOVE_DRAWN: &str = "a moved block is marked, banded as moved, and names its other end";
    const MOVED_PATH: &str = "moved.rs";
    const MOVED_BEFORE: &str =
        "fn moved() {\n    work();\n}\nlet a = 1;\nlet b = 2;\nlet c = 3;\nlet d = 4;\n";
    const MOVED_AFTER: &str =
        "let a = 1;\nlet b = 2;\nlet c = 3;\nlet d = 4;\nfn moved() {\n    work();\n}\n";
    const MOVED_OPENS: &str = "fn moved()";
    const MOVED_PANE: Rect = Rect {
        x: 0,
        y: 0,
        width: 80,
        height: 10,
    };

    #[test]
    fn a_moved_block_names_its_other_end() {
        let rows = unified(MOVED_PATH, MOVED_BEFORE, MOVED_AFTER).rows;
        let mut tab = Tab::synthetic(Path::new(MOVED_PATH), MOVED_PATH.to_owned(), rows, 0);
        let styles = WorkbenchStyles::default();
        let mut surface = Surface::empty(MOVED_PANE);
        paint_tab(
            &mut surface,
            MOVED_PANE,
            &mut tab,
            &styles,
            false,
            false,
            false,
        );
        let painted: Vec<String> = (0..MOVED_PANE.height)
            .map(|y| {
                (0..MOVED_PANE.width)
                    .map(|x| surface[(x, y)].symbol())
                    .collect()
            })
            .collect();
        let opens: Vec<(usize, &String)> = painted
            .iter()
            .enumerate()
            .filter(|(_, row)| row.contains(MOVED_OPENS))
            .collect();
        let [(removed_y, removed), (added_y, added)] = opens[..] else {
            panic!("{MOVE_DRAWN}: {painted:?}")
        };
        let code_x = removed.find(MOVED_OPENS).unwrap_or_default() as u16;

        assert!(
            removed.contains(MARK_MOVED) && added.contains(MARK_MOVED),
            "{MOVE_DRAWN}: {painted:?}"
        );
        assert!(
            removed
                .trim_end()
                .ends_with(&Counterpart::To(5).to_string()),
            "{MOVE_DRAWN}: {painted:?}"
        );
        assert!(
            added
                .trim_end()
                .ends_with(&Counterpart::From(1).to_string()),
            "{MOVE_DRAWN}: {painted:?}"
        );
        for y in [removed_y, added_y] {
            assert_eq!(
                surface[(code_x, y as u16)].bg,
                styles.diff_moved.bg.unwrap_or_default(),
                "{MOVE_DRAWN}"
            );
        }
    }

    /// Two two-column titles, so every tab spans ` ab \u{d7} ` and the second
    /// starts where the first ended.
    fn editor(dirty: bool) -> Editor {
        let mut editor = Editor::default();
        for title in ["ab", "cd"] {
            let mut tab = Tab::synthetic(
                Path::new(title),
                title.to_owned(),
                vec![DiffRow::default()],
                0,
            );
            if dirty {
                let edit = tab.buffer.insert("x");
                tab.record(edit);
            }
            editor.push(tab);
        }
        editor
    }

    fn hit(index: usize, part: TabPart) -> Option<TabHit> {
        Some(TabHit { index, part })
    }

    #[test_case(0, hit(0, TabPart::Menu) ; "the gap in front of a tab reaches its mark")]
    #[test_case(1, hit(0, TabPart::Menu) ; "and so does the mark itself")]
    #[test_case(2, hit(0, TabPart::Body) ; "the gap after the mark selects the tab")]
    #[test_case(3, hit(0, TabPart::Body) ; "and so does the title")]
    #[test_case(6, hit(0, TabPart::Close) ; "the close mark is its own target")]
    #[test_case(7, hit(0, TabPart::Body) ; "the gap after the close mark is not it")]
    #[test_case(8, hit(1, TabPart::Menu) ; "the next tab starts where the last ended")]
    #[test_case(14, hit(1, TabPart::Close) ; "every tab has its own close mark")]
    #[test_case(16, None ; "past the last tab is nothing")]
    fn a_column_falls_on_the_tab_the_strip_painted(column: u16, expected: Option<TabHit>) {
        assert_eq!(
            tab_at(&editor(false), column, strip(0)),
            expected,
            "{WRONG_TAB}"
        );
    }

    #[test]
    fn a_dirty_mark_shifts_the_close_mark_along_with_the_title() {
        assert_eq!(
            tab_at(&editor(true), 7, strip(0)),
            hit(0, TabPart::Close),
            "{WRONG_TAB}"
        );
    }

    #[test]
    fn the_origin_is_taken_off_before_the_strip_is_measured() {
        let editor = editor(false);

        assert_eq!(
            tab_at(&editor, 11, strip(0)),
            tab_at(&editor, 14, strip(3)),
            "{WRONG_TAB}"
        );
        assert_eq!(tab_at(&editor, 2, strip(3)), None, "{WRONG_TAB}");
    }

    /// Both tabs span eight columns, so a strip fifteen wide has room for one
    /// and the second is the one the cursor is on.
    #[test]
    fn a_strip_too_narrow_for_both_shows_the_active_one() {
        let editor = editor(false);

        assert_eq!(visible_range(&editor, 16), 0..2, "{WRONG_STRIP}");
        assert_eq!(visible_range(&editor, 15), 1..2, "{WRONG_STRIP}");
    }

    /// The strip is measured from the tab it is showing, so the first column
    /// of a scrolled strip is the second tab rather than the first.
    #[test]
    fn a_scrolled_strip_measures_from_what_it_shows() {
        let editor = editor(false);

        assert_eq!(
            tab_at(&editor, 3, Rect::new(0, 0, 15, 1)),
            hit(1, TabPart::Body),
            "{WRONG_TAB}"
        );
    }

    #[test_case(true, 5, true ; "content past the pane takes a column")]
    #[test_case(true, 4, false ; "content that fits keeps the whole width")]
    #[test_case(false, 40, false ; "a bar turned off takes nothing")]
    fn a_pane_gives_up_a_column_only_when_it_has_something_to_say(
        enabled: bool,
        total: usize,
        expected: bool,
    ) {
        let area = Rect::new(0, 0, 20, 4);

        let (rows, bar) = scroll_column(enabled, area, total);

        assert_eq!(bar.is_some(), expected, "{WRONG_BAR}");
        assert_eq!(rows.width, area.width - u16::from(expected), "{WRONG_BAR}");
        // The pane, not the reserved column: the bar measures its own touch
        // margin against what the pane can spare.
        assert_eq!(bar, expected.then_some(area), "{WRONG_BAR}");
    }

    /// A bar in a one-column pane would be the whole pane.
    #[test]
    fn a_pane_too_narrow_for_a_bar_keeps_what_it_has() {
        let (rows, bar) = scroll_column(true, Rect::new(0, 0, 1, 4), 40);

        assert!(bar.is_none(), "{WRONG_BAR}");
        assert_eq!(rows.width, 1, "{WRONG_BAR}");
    }

    #[test]
    fn an_empty_strip_shows_nothing() {
        assert_eq!(visible_range(&Editor::default(), 80), 0..0, "{WRONG_STRIP}");
    }

    #[test_case(0, None ; "the gap in front of a segment is not a button")]
    #[test_case(1, Some(SidebarView::Explorer) ; "the first label switches to the explorer")]
    #[test_case(5, Some(SidebarView::Explorer) ; "the whole label is the button")]
    #[test_case(7, Some(SidebarView::SourceControl) ; "the second label switches to source control")]
    #[test_case(11, Some(SidebarView::Search) ; "the third label switches to search")]
    #[test_case(15, None ; "past the last label is nothing")]
    fn a_column_falls_on_the_view_the_header_painted(column: u16, expected: Option<SidebarView>) {
        assert_eq!(header_at(column, 0), expected, "{WRONG_VIEW}");
    }

    #[test_case(Focus::Editor, keys::SAVE ; "the editor is offered save")]
    #[test_case(Focus::Sidebar, keys::VIEW_EXPLORER ; "the sidebar is offered its views")]
    fn the_focused_pane_leads_the_status_hints(focus: Focus, expected: keys::Bind) {
        let mut workbench = Workbench::new(WorkbenchStyles::default());
        workbench.focus = focus;
        assert_eq!(
            workbench.status_hints().first().map(|(bind, _)| *bind),
            Some(expected),
            "{WRONG_HINT}"
        );
    }

    #[test]
    fn hint_rects_cover_the_glyphs_and_not_the_gap_before_them() {
        let row = Rect { height: 1, ..FRAME };
        let styles = WorkbenchStyles::default();
        let mut surface = Surface::empty(row);
        let painted = hints(&GOTO_HINTS, None, &styles);
        chrome::render_line(
            &mut surface,
            row,
            chrome::status_line(Vec::new(), painted, row.width, styles.dim),
        );

        let rects = hint_rects(&GOTO_HINTS, row);

        let covered: Vec<String> = rects
            .iter()
            .map(|rect| {
                (rect.x..rect.right())
                    .map(|column| surface[(column, rect.y)].symbol())
                    .collect()
            })
            .collect();
        assert_eq!(covered, GOTO_PAINTED, "{WRONG_HINT_RECT}");
        assert_eq!(
            rects.last().map(|rect| rect.right()),
            Some(row.right()),
            "{WRONG_HINT_RECT}"
        );
    }

    #[test_case(0, None ; "the gap in front of a button is not it")]
    #[test_case(1, Some(Toggle::Case) ; "the first label toggles case")]
    #[test_case(4, Some(Toggle::Word) ; "the second label toggles whole word")]
    #[test_case(7, Some(Toggle::Regex) ; "the third label toggles regex")]
    #[test_case(9, None ; "past the last label is nothing")]
    fn a_column_falls_on_the_button_the_row_painted(column: u16, expected: Option<Toggle>) {
        assert_eq!(toggle_at(column, 0), expected, "{WRONG_TOGGLE}");
    }

    const CHANGE: ScmRow = ScmRow::Change { index: 0, depth: 0 };
    const FOLDER: ScmRow = ScmRow::Directory(0);

    #[test_case(Section::Unstaged, None => vec![Control::Revert, Control::Stage] ; "an unstaged header stages or reverts everything")]
    #[test_case(Section::Staged, None => vec![Control::Stage] ; "a staged header unstages everything")]
    #[test_case(Section::Unstaged, Some(CHANGE) => vec![Control::Open, Control::Revert, Control::Stage] ; "an unstaged file opens, reverts and stages")]
    #[test_case(Section::Unstaged, Some(FOLDER) => vec![Control::Revert, Control::Stage] ; "an unstaged folder reverts everything under it")]
    #[test_case(Section::Staged, Some(CHANGE) => vec![Control::Open, Control::Stage] ; "a staged file also opens")]
    #[test_case(Section::Staged, Some(FOLDER) => vec![Control::Stage] ; "a folder never opens, having no file to open")]
    #[test_case(Section::Graph, None => vec![Control::Source, Control::Fetch, Control::Pull, Control::Push] ; "the graph header picks its history and reaches the remote")]
    #[test_case(Section::Graph, Some(ScmRow::Commit(0)) => Vec::<Control>::new() ; "a commit stages nothing")]
    fn a_row_offers_the_controls_it_can_act_on(
        section: Section,
        row: Option<ScmRow>,
    ) -> Vec<Control> {
        scm_controls(section, row).to_vec()
    }

    /// A ten column row keeping two columns for its git letter, so a strip of
    /// two controls runs from column two to column seven.
    fn change_strip(column: u16) -> Option<Control> {
        let controls = scm_controls(Section::Staged, Some(CHANGE));
        control_at(column, Rect::new(0, 0, 10, 1), CHANGE_TRAILING, controls)
    }

    #[test_case(1 => None ; "the name reaches up to the strip")]
    #[test_case(2 => Some(Control::Open) ; "the air in front of a control belongs to it")]
    #[test_case(3 => Some(Control::Open) ; "and so does the mark itself")]
    #[test_case(4 => Some(Control::Open) ; "and the air after it")]
    #[test_case(5 => Some(Control::Stage) ; "the next column is the next control")]
    #[test_case(7 => Some(Control::Stage) ; "up to its last column")]
    #[test_case(8 => None ; "the git letter is not a control")]
    fn a_column_falls_on_the_control_the_row_painted(column: u16) -> Option<Control> {
        change_strip(column)
    }

    #[test]
    fn a_row_too_narrow_for_a_strip_answers_nothing() {
        let controls = scm_controls(Section::Staged, Some(CHANGE));
        let narrow = Rect::new(0, 0, 3, 1);
        for column in 0..narrow.width {
            assert_eq!(
                control_at(column, narrow, CHANGE_TRAILING, controls),
                None,
                "{WRONG_CONTROL}"
            );
        }
    }

    /// One entry of the explorer, so a case only has to say what it changes.
    fn entry(kind: EntryKind, depth: usize) -> TreeRow {
        TreeRow {
            path: WorkbenchPath::Local(Path::new(TREE_NAME).to_path_buf()),
            resource: None,
            name: TREE_NAME.to_owned(),
            depth,
            kind,
            expanded: false,
            git: None,
            agent_touched: false,
            ignored: false,
        }
    }

    #[test_case(None, false, false => WorkbenchStyles::default().text ; "a file nobody has changed is plain")]
    #[test_case(Some(GitMark::Modified), false, false => WorkbenchStyles::default().git_modified ; "a changed file wears its mark's colour")]
    #[test_case(None, true, false => WorkbenchStyles::default().dim ; "an ignored file is drawn back")]
    #[test_case(Some(GitMark::Untracked), true, false => WorkbenchStyles::default().dim ; "ignored beats whatever git says about it")]
    #[test_case(Some(GitMark::Modified), true, true => WorkbenchStyles::default().selected ; "the cursor beats both")]
    fn a_file_is_painted_by_what_it_is(
        git: Option<GitMark>,
        ignored: bool,
        selected: bool,
    ) -> Style {
        let row = TreeRow {
            git,
            ignored,
            ..entry(EntryKind::File, 0)
        };
        tree_style(&row, selected, &WorkbenchStyles::default())
    }

    #[test_case(false => WorkbenchStyles::default().directory ; "a directory has a colour of its own")]
    #[test_case(true => WorkbenchStyles::default().dim ; "one git skips is drawn back like everything under it")]
    fn a_directory_is_painted_by_whether_git_looks_at_it(ignored: bool) -> Style {
        let row = TreeRow {
            ignored,
            ..entry(EntryKind::Directory, 0)
        };
        tree_style(&row, false, &WorkbenchStyles::default())
    }

    /// What a row reads as once painted, without the filler that pads it out.
    fn painted(row: &TreeRow) -> String {
        tree_row(row, false, false, &WorkbenchStyles::default(), TREE_WIDTH)
            .0
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>()
            .trim_end()
            .to_owned()
    }

    #[test_case(0 => format!("{MENU_MARK}   {TREE_NAME}") ; "a row at the root has no folder to point at")]
    #[test_case(1 => format!("{MENU_MARK} \u{2502}   {TREE_NAME}") ; "one level in stands under one rule")]
    #[test_case(3 => format!("{MENU_MARK} \u{2502} \u{2502} \u{2502}   {TREE_NAME}") ; "and every level after it adds another")]
    fn a_nested_row_stands_under_a_rule_for_each_level(depth: usize) -> String {
        painted(&entry(EntryKind::File, depth))
    }

    /// What one graph row reads as once painted, without the filler that pads
    /// it out to the sidebar's width.
    fn graph_text(line: &Line<'static>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect::<String>()
            .trim_end()
            .to_owned()
    }

    fn a_commit(id: &str, parents: &[&str]) -> Commit {
        Commit {
            id: id.to_owned(),
            summary: COMMIT_SUMMARY.to_owned(),
            body: None,
            author: COMMIT_AUTHOR.to_owned(),
            email: String::new(),
            committed: 0,
            parents: parents.iter().map(|parent| (*parent).to_owned()).collect(),
        }
    }

    fn a_ref(kind: RefKind, name: &str) -> Ref {
        Ref {
            kind,
            name: name.to_owned(),
        }
    }

    /// `log` laid out as a local repository pages it out, `HEAD` on its first
    /// commit, with `refs` pointing at the commits in order.
    fn history(log: Vec<Commit>, refs: Vec<Vec<Ref>>, upstream: Option<Upstream>) -> History {
        let head = log.first().map(|commit| commit.id.clone());
        let graph: Vec<GraphCommit<'_>> = log
            .iter()
            .map(|commit| GraphCommit {
                id: &commit.id,
                parents: &commit.parents,
            })
            .collect();
        let context = GraphContext {
            head: head.as_deref(),
            upstream: upstream.as_ref(),
            changes: true,
            ..GraphContext::default()
        };
        let layout = layout(&graph, &context, 0..graph.len());
        let mut refs = refs.into_iter();
        let commits = log
            .into_iter()
            .map(|commit| HistoryCommit {
                commit,
                refs: refs.next().unwrap_or_default(),
                boundary: false,
                remote_only: false,
            })
            .collect();
        let mut history = History::default();
        history.extend(GraphPage {
            history: HistoryPage {
                commits,
                next: None,
                head,
                shallow: false,
            },
            layout,
            upstream,
        });
        history
    }

    /// `h` on `m`, which merges `s` into `b`, both on the root `a`.
    fn merged() -> History {
        history(
            vec![
                a_commit("h", &["m"]),
                a_commit("m", &["b", "s"]),
                a_commit("s", &["a"]),
                a_commit("b", &["a"]),
                a_commit("a", &[]),
            ],
            Vec::new(),
            None,
        )
    }

    /// One branch and its upstream a commit apart each way.
    fn diverged() -> History {
        history(
            vec![
                a_commit("h", &["base"]),
                a_commit("u", &["base"]),
                a_commit("base", &[]),
            ],
            Vec::new(),
            Some(Upstream {
                name: UPSTREAM.to_owned(),
                tip: Some("u".to_owned()),
                ahead: 1,
                behind: 1,
                merge_base: Some("base".to_owned()),
            }),
        )
    }

    /// Every row of `history` as painted, incoming and outgoing rows included.
    fn graph_rows(history: &History, width: u16) -> Vec<Line<'static>> {
        let styles = WorkbenchStyles::default();
        let mut commit = 0;
        history
            .rows()
            .iter()
            .enumerate()
            .map(|(index, row)| match row.id {
                None => marker_row(history, index, false, false, &styles, width),
                Some(_) => {
                    commit += 1;
                    commit_row(history, commit - 1, false, false, &styles, width)
                }
            })
            .collect()
    }

    /// The graph column of every row: its first `cells` cells.
    fn graph_columns(history: &History, width: u16, cells: usize) -> Vec<String> {
        graph_rows(history, width)
            .iter()
            .map(|line| graph_text(line).chars().take(cells).collect())
            .collect()
    }

    #[test_case(false => format!("\u{25c6} {COLLAPSED_MARK}{COMMIT_ID}") ; "a closed commit says it opens")]
    #[test_case(true => format!("\u{25c6} {EXPANDED_MARK}{COMMIT_ID}") ; "an open one says it closes")]
    fn a_commit_row_says_whether_it_is_showing_what_it_changed(expanded: bool) -> String {
        let history = history(vec![a_commit(COMMIT_ID, &[])], Vec::new(), None);
        let line = commit_row(
            &history,
            0,
            expanded,
            false,
            &WorkbenchStyles::default(),
            GRAPH_WIDTH,
        );

        let text = graph_text(&line);
        assert!(text.ends_with(COMMIT_AUTHOR), "{WRONG_PAINT}");
        let end = text.find(COMMIT_ID).expect("the id") + COMMIT_ID.len();
        text[..end].to_owned()
    }

    #[test]
    fn a_linear_history_runs_down_one_lane() {
        let history = history(
            vec![
                a_commit("c", &["b"]),
                a_commit("b", &["a"]),
                a_commit("a", &[]),
            ],
            Vec::new(),
            None,
        );

        assert_eq!(
            graph_columns(&history, GRAPH_WIDTH, 2),
            ["\u{25c6} ", "\u{25cf} ", "\u{25cf} "],
            "{WRONG_LANES}"
        );
    }

    #[test]
    fn a_branch_leaves_a_merge_and_rejoins_at_its_base() {
        assert_eq!(
            graph_columns(&merged(), GRAPH_WIDTH, 4),
            [
                "\u{25c6}   ",
                "\u{25c9}\u{2500}\u{256e} ",
                "\u{2502} \u{25cf} ",
                "\u{25cf} \u{2502} ",
                "\u{25cf}\u{2500}\u{256f} ",
            ],
            "{WRONG_LANES}"
        );
    }

    #[test]
    fn lanes_past_a_third_of_the_row_fold_into_one_slot() {
        let history = history(
            vec![
                a_commit("m", &["a", "b", "c"]),
                a_commit("c", &[]),
                a_commit("b", &[]),
                a_commit("a", &[]),
            ],
            Vec::new(),
            None,
        );

        assert_eq!(
            graph_columns(&history, NARROW_GRAPH_WIDTH, 4),
            [
                "\u{25c6}\u{2500}\u{2026} ",
                "\u{2502} \u{25cf} ",
                "\u{2502} \u{25cf} ",
                "\u{25cf}   ",
            ],
            "{WRONG_LANES}"
        );
    }

    #[test_case(0 => "\u{2502}   " ; "under the tip its one lane runs on")]
    #[test_case(1 => "\u{2502} \u{2502} " ; "under a merge both parents' lanes run on")]
    #[test_case(2 => "\u{2502} \u{2502} " ; "under a branch commit the trunk runs beside it")]
    #[test_case(4 => "    " ; "under the root nothing runs on")]
    fn a_path_under_a_commit_keeps_its_lanes_unbroken(commit: usize) -> String {
        let history = merged();
        let styles = WorkbenchStyles::default();
        let lanes = under_lanes(&history, history.node(commit), &styles, GRAPH_WIDTH);
        let file = CommitPath {
            relative: TREE_NAME.to_owned(),
            from: None,
            mark: GitMark::Modified,
            stats: None,
        };
        let (row, _) = commit_file_row(
            &file,
            1,
            false,
            false,
            &styles,
            GRAPH_WIDTH - chrome::spans_width(&lanes) as u16,
        );

        let text = graph_text(&behind(lanes, row));
        assert!(text.ends_with(GitMark::Modified.letter()), "{WRONG_PAINT}");
        text.chars().take(4).collect()
    }

    #[test_case(0 => "\u{25cc}   \u{25b8} \u{2191} Outgoing changes" ; "the outgoing row sits above HEAD")]
    #[test_case(3 => "\u{2502} \u{25cc} \u{25b8} \u{2193} Incoming changes (origin/main)" ; "the incoming row names the upstream above the merge base")]
    fn a_diverged_branch_shows_what_each_side_lacks(row: usize) -> String {
        graph_text(&graph_rows(&diverged(), GRAPH_WIDTH)[row])
    }

    #[test_case(BADGE_ROOM_ALL => " [main] [origin/main] [v1.0]" ; "every badge that fits is shown")]
    #[test_case(BADGE_ROOM_ONE => " [main] +2" ; "the rest are counted")]
    #[test_case(BADGE_ROOM_COUNT => " +3" ; "with no room for a badge only the count is left")]
    #[test_case(0 => "" ; "with no room at all nothing is")]
    fn ref_badges_truncate_into_a_count(room: usize) -> String {
        let refs = [
            a_ref(RefKind::Head, "main"),
            a_ref(RefKind::Remote, UPSTREAM),
            a_ref(RefKind::Tag, "v1.0"),
        ];
        let styles = WorkbenchStyles::default();
        let badges = ref_badges(&refs, room, &styles);

        if let [first, second, ..] = badges.as_slice()
            && room >= BADGE_ROOM_ALL
        {
            assert_eq!(
                first.style,
                styles.accent.add_modifier(Modifier::BOLD),
                "{WRONG_BADGE}"
            );
            assert_eq!(second.style, styles.dim, "{WRONG_BADGE}");
        }
        badges.iter().map(|span| span.content.as_ref()).collect()
    }

    /// A branch a commit ahead of its upstream and one behind, over a merge,
    /// painted into a buffer the width of a narrow sidebar.
    #[test]
    fn a_small_graph_paints_lanes_beside_its_commits() {
        let mut log = vec![
            a_commit("f1", &["m1"]),
            a_commit("u1", &["m1"]),
            a_commit("m1", &["b1", "t1"]),
            a_commit("t1", &["b1"]),
            a_commit("b1", &[]),
        ];
        for (commit, summary) in log.iter_mut().zip(SAMPLE_SUMMARIES) {
            commit.summary = summary.to_owned();
        }
        let history = history(
            log,
            vec![
                vec![a_ref(RefKind::Head, "main")],
                vec![a_ref(RefKind::Remote, UPSTREAM)],
                vec![a_ref(RefKind::Tag, "v1.0"), a_ref(RefKind::Branch, "topic")],
            ],
            Some(sample_upstream()),
        );

        assert_eq!(painted_graph(&history), SAMPLE, "{WRONG_LANES}");
    }

    /// The same graph as a workspace log reports it, which has to paint the
    /// way a local repository's does.
    #[test]
    fn a_workspace_log_paints_its_badges_and_both_sides_of_the_divergence() {
        let revision = |id: &str| ScmRevision::new(id).expect("a revision");
        let commit = |id: &str, parents: &[&str], summary: &str| ScmCommit {
            id: revision(id),
            parents: parents.iter().map(|parent| revision(parent)).collect(),
            author_name: COMMIT_AUTHOR.to_owned(),
            author_email: String::new(),
            committed_unix_seconds: 0,
            summary: summary.to_owned(),
            body: None,
        };
        let reference = |kind: ScmRefKind, name: &str, target: &str| ScmRef {
            name: name.to_owned(),
            kind,
            target: revision(target),
        };
        let mut scm = Scm::default();
        scm.open_workspace();

        scm.apply_workspace_snapshot(Snapshot {
            repository: ScmRepository {
                handle: ResourceId::new("repository").expect("a handle"),
                resource_id: ResourceId::new("repository").expect("a resource"),
                root: WorkspacePath::root(),
                identity: revision("identity"),
                revisions: ScmRepositoryRevisions {
                    repository: revision("repository"),
                    head: revision("f1"),
                    index: revision("index"),
                    worktree: revision("worktree"),
                },
            },
            status: Vec::new(),
            commits: vec![
                commit("f1", &["m1"], SAMPLE_SUMMARIES[0]),
                commit("u1", &["m1"], SAMPLE_SUMMARIES[1]),
                commit("m1", &["b1", "t1"], SAMPLE_SUMMARIES[2]),
                commit("t1", &["b1"], SAMPLE_SUMMARIES[3]),
                commit("b1", &[], SAMPLE_SUMMARIES[4]),
            ],
            refs: vec![
                reference(ScmRefKind::Head, "main", "f1"),
                reference(ScmRefKind::Remote, UPSTREAM, "u1"),
                reference(ScmRefKind::Tag, "v1.0", "m1"),
                reference(ScmRefKind::Branch, "topic", "m1"),
            ],
            head: Some(revision("f1")),
            upstream: Some(ScmUpstream {
                name: UPSTREAM.to_owned(),
                tip: Some(revision("u1")),
                ahead: 1,
                behind: 1,
                merge_base: Some(revision("m1")),
            }),
            warnings: Vec::new(),
        });

        assert_eq!(painted_graph(scm.history()), SAMPLE, "{WRONG_LANES}");
    }

    /// A workspace log carries whole ids, which every request about a commit
    /// needs, so only the painted row cuts them.
    #[test]
    fn a_workspace_row_shows_a_short_id_and_keeps_the_whole_one() {
        let entry = HistoryCommit {
            commit: a_commit(FULL_ID, &[]),
            refs: Vec::new(),
            boundary: false,
            remote_only: false,
        };

        let history = History::laid_out(vec![entry], Some(FULL_ID), None);

        let row = &painted_graph(&history)[0];
        assert!(
            row.contains(&format!("{} {COMMIT_SUMMARY}", &FULL_ID[..SHORT_ID])),
            "{WRONG_ID}: {row}"
        );
        assert!(!row.contains(FULL_ID), "{WRONG_ID}: {row}");
        assert_eq!(history.commits()[0].id, FULL_ID, "{WRONG_ID}");
    }

    fn sample_upstream() -> Upstream {
        Upstream {
            name: UPSTREAM.to_owned(),
            tip: Some("u1".to_owned()),
            ahead: 1,
            behind: 1,
            merge_base: Some("m1".to_owned()),
        }
    }

    /// Every row of `history` painted into a buffer [`SAMPLE_WIDTH`] wide.
    fn painted_graph(history: &History) -> Vec<String> {
        let lines = graph_rows(history, SAMPLE_WIDTH);
        let area = Rect::new(0, 0, SAMPLE_WIDTH, lines.len() as u16);
        let mut buffer = Surface::empty(area);
        for (y, line) in lines.into_iter().enumerate() {
            chrome::render_line(
                &mut buffer,
                Rect {
                    y: y as u16,
                    height: 1,
                    ..area
                },
                line,
            );
        }
        (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect()
    }

    #[test]
    fn the_rules_are_faint_so_the_name_is_still_what_the_row_says() {
        let styles = WorkbenchStyles::default();
        let (line, _) = tree_row(
            &entry(EntryKind::File, 2),
            false,
            false,
            &styles,
            TREE_WIDTH,
        );

        assert_eq!(line.spans[0].style, styles.dim, "{WRONG_HANDLE}");
        assert_eq!(line.spans[1].style, styles.border, "{WRONG_GUIDES}");
        assert_eq!(line.spans[2].style, styles.text, "{WRONG_PAINT}");
    }

    /// The handle sits at the left margin whatever the row is, so a press
    /// reaches it without the depth of the row entering into it.
    #[test_case(FRAME.x, 0 => true ; "the mark itself is the handle")]
    #[test_case(FRAME.x + 1, 0 => true ; "and so is the gap that follows it")]
    #[test_case(FRAME.x + 2, 0 => false ; "the rules past it belong to the row")]
    #[test_case(FRAME.x + 2, 3 => false ; "however deep the row is nested")]
    #[test_case(FRAME.x - 1, 0 => false ; "and a column left of the pane reaches nothing")]
    fn a_press_at_the_left_margin_reaches_the_handle(column: u16, depth: usize) -> bool {
        assert!(
            painted(&entry(EntryKind::File, depth)).starts_with(MENU_MARK),
            "{HANDLE_MISPLACED}"
        );

        on_menu_mark(column, FRAME.x)
    }

    fn menu(at: (u16, u16)) -> Menu {
        Menu::for_row(&entry(EntryKind::File, 0), at, &RowOffer::ALL)
    }

    #[test]
    fn the_panel_hangs_under_the_cell_it_was_asked_for() {
        let panel = menu_panel(&menu((4, 2)), FRAME);

        assert_eq!((panel.x, panel.y), (4, 3), "{PANEL_MISPLACED}");
    }

    /// A row near the bottom is where a menu is asked for most, since that is
    /// where a long tree ends.
    #[test]
    fn a_panel_with_no_room_under_it_stands_over_the_cell_instead() {
        let anchor = FRAME.bottom() - 1;

        let panel = menu_panel(&menu((4, anchor)), FRAME);

        assert_eq!(panel.bottom(), anchor, "{PANEL_MISPLACED}");
        assert!(panel.y >= FRAME.y, "{PANEL_OFF_FRAME}");
    }

    #[test]
    fn a_panel_asked_for_at_the_right_edge_is_pulled_back_inside() {
        let panel = menu_panel(&menu((FRAME.right() - 2, 0)), FRAME);

        assert_eq!(panel.right(), FRAME.right(), "{PANEL_OFF_FRAME}");
        assert!(panel.x >= FRAME.x, "{PANEL_OFF_FRAME}");
    }

    /// Every label has to fit, or the menu says something other than what it
    /// does.
    #[test]
    fn the_panel_is_wide_enough_for_the_longest_label() {
        let menu = menu((0, 0));

        let panel = menu_panel(&menu, FRAME);

        assert!(panel.width as usize > menu.width(), "{PANEL_MISPLACED}");
    }
}
