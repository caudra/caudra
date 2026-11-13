//! Every colour the workbench paints, resolved once by the host.
//!
//! The crate never reads Caudra's theme directly. `caudra-ui` owns the theme
//! and would be a circular dependency, so it builds this struct instead and
//! hands it over whenever the theme generation moves.

use caudra_files::scm::graph::LaneColor;
use ratatui::style::{Color, Modifier, Style};

use crate::editor::text_field::FieldStyles;

/// The accent colours a terminal theme lends the graph. Fewer than the layout
/// hands out, so two of its colours share each one.
pub const GRAPH_PALETTE: usize = 5;

#[derive(Clone, Debug, PartialEq)]
pub struct WorkbenchStyles {
    pub background: Style,
    pub text: Style,
    pub dim: Style,
    pub border: Style,
    pub title: Style,
    pub selected: Style,
    /// What the pointer is resting on. Never painted over an already selected
    /// row, so the two are not asked to mean different things at once.
    pub hover: Style,
    pub accent: Style,
    pub directory: Style,
    pub tab_active: Style,
    pub tab_inactive: Style,
    pub gutter: Style,
    pub cursor: Style,
    pub selection: Style,
    pub error: Style,
    pub git_modified: Style,
    pub git_added: Style,
    pub git_deleted: Style,
    pub git_untracked: Style,
    pub git_conflicted: Style,
    pub diff_old: Style,
    pub diff_new: Style,
    pub diff_old_emphasis: Style,
    pub diff_new_emphasis: Style,
    pub diff_moved: Style,
    pub diff_line_nr: Style,
    pub match_highlight: Style,
    /// A match on the selected row, which the plain one cannot paint: it carries
    /// no background, so it would punch the selection bar out of the run.
    pub match_highlight_selected: Style,
    /// The match the cursor is on, told apart from the rest of them.
    pub current_match: Style,
    pub agent_touched: Style,
    /// The checked-out branch's line in the commit graph.
    pub graph_current: Style,
    /// The line of the branch the checked-out branch tracks.
    pub graph_remote: Style,
    /// The shared line below where the two diverged.
    pub graph_base: Style,
    /// The colours every other line takes in turn.
    pub graph_palette: [Style; GRAPH_PALETTE],
}

impl WorkbenchStyles {
    /// The style a line of the commit graph is drawn in.
    pub fn lane(&self, color: LaneColor) -> Style {
        match color {
            LaneColor::Current => self.graph_current,
            LaneColor::Remote => self.graph_remote,
            LaneColor::Base => self.graph_base,
            LaneColor::Palette(index) => self.graph_palette[usize::from(index) % GRAPH_PALETTE],
        }
    }

    /// A one-line field in the buffer's own caret and selection, so typing
    /// anywhere in the workbench looks like typing in a file.
    pub fn field(&self) -> FieldStyles {
        FieldStyles {
            text: self.text,
            selection: self.selection,
            caret: self.cursor,
            placeholder: self.dim,
        }
    }
}

impl Default for WorkbenchStyles {
    fn default() -> Self {
        let text = Style::default();
        let dim = Style::default().fg(Color::DarkGray);
        Self {
            background: Style::default(),
            text,
            dim,
            border: dim,
            title: text.add_modifier(Modifier::BOLD),
            selected: Style::default().add_modifier(Modifier::REVERSED),
            hover: Style::default().add_modifier(Modifier::REVERSED),
            accent: Style::default().fg(Color::Cyan),
            directory: Style::default().fg(Color::Blue),
            tab_active: text.add_modifier(Modifier::BOLD),
            tab_inactive: dim,
            gutter: dim,
            cursor: Style::default().add_modifier(Modifier::REVERSED),
            selection: Style::default().bg(Color::DarkGray),
            error: Style::default().fg(Color::Red),
            git_modified: Style::default().fg(Color::Yellow),
            git_added: Style::default().fg(Color::Green),
            git_deleted: Style::default().fg(Color::Red),
            git_untracked: Style::default().fg(Color::Green),
            git_conflicted: Style::default().fg(Color::Red),
            // Backgrounds, not foregrounds: a diff row is a band the syntax
            // colours show through, so a foreground here would erase them.
            diff_old: Style::default().bg(Color::Rgb(0x3d, 0x1c, 0x1c)),
            diff_new: Style::default().bg(Color::Rgb(0x1c, 0x30, 0x20)),
            diff_old_emphasis: Style::default().bg(Color::Rgb(0x5c, 0x2a, 0x2a)),
            diff_new_emphasis: Style::default().bg(Color::Rgb(0x2a, 0x4a, 0x30)),
            diff_moved: Style::default().bg(Color::Rgb(0x2e, 0x26, 0x40)),
            diff_line_nr: dim,
            match_highlight: Style::default().fg(Color::Black).bg(Color::Yellow),
            match_highlight_selected: Style::default().fg(Color::Black).bg(Color::Yellow),
            current_match: Style::default().fg(Color::Black).bg(Color::Cyan),
            agent_touched: Style::default().fg(Color::Magenta),
            graph_current: Style::default().fg(Color::Cyan),
            graph_remote: Style::default().fg(Color::Blue),
            graph_base: Style::default().fg(Color::Magenta),
            graph_palette: [
                Color::Green,
                Color::Yellow,
                Color::LightBlue,
                Color::LightMagenta,
                Color::Red,
            ]
            .map(|color| Style::default().fg(color)),
        }
    }
}
