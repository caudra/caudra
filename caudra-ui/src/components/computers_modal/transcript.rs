//! Paints a kept transcript into rows. It takes a while for a long one, so the
//! modal runs it off the UI loop.

use std::borrow::Cow;

use ratatui::style::Style;
use ratatui::text::{Line, Span};

use super::read::{Entry, EntryKind, Transcript};
use crate::components::code_view::WrappedRows;
use crate::components::document_view::{MAX_ROWS, Painted};
use crate::components::task_card::literal_body;
use crate::markdown::text_to_rows;
use crate::theme::{self, Theme};

pub(super) const INCOMPLETE_DETAIL: &str =
    "The computer may hold newer messages. They are copied once it is connected.";
pub(super) const PARTIAL: &str = "Part of this stayed in the computer.";
pub(super) const READ_ONLY: &str = "This is a read-only copy. The session can continue only in the computer it ran in, while that computer is connected.";
pub(super) const NO_ENTRIES: &str = "This session has no messages yet.";

/// The rows above the transcript, which stay while it scrolls.
pub(super) fn header(transcript: &Transcript, width: u16) -> Vec<Line<'static>> {
    let theme = theme::current();
    let mut lines = vec![
        styled(transcript.title.clone(), theme.heading),
        styled(transcript.detail.clone(), theme.status_dim),
    ];
    if transcript.incomplete {
        lines.push(styled(INCOMPLETE_DETAIL, theme.status_notice));
    }
    lines.push(styled(READ_ONLY, theme.status_dim));
    WrappedRows::new(lines, 0, width).lines()
}

/// The newest rows of `transcript`, as many as a document shows and enough
/// more for it to say that earlier ones are left out.
pub(super) fn paint(transcript: &Transcript, width: u16) -> Painted {
    let theme = theme::current();
    if transcript.entries.is_empty() {
        return Painted::new(
            vec![styled(NO_ENTRIES, theme.status_dim)],
            Vec::new(),
            Vec::new(),
        );
    }
    let mut blocks = Vec::new();
    let mut rows = 0;
    for entry in transcript.entries.iter().rev() {
        let block = entry_rows(entry, width, &theme);
        rows += block.len();
        blocks.push(block);
        if rows > MAX_ROWS {
            break;
        }
    }
    let mut lines = Vec::with_capacity(rows);
    let mut anchors = Vec::with_capacity(blocks.len());
    for block in blocks.into_iter().rev() {
        anchors.push(lines.len());
        lines.extend(block);
    }
    lines.pop();
    Painted::new(lines, Vec::new(), anchors)
}

/// The whole transcript as text, for the clipboard.
pub(super) fn plain(transcript: &Transcript) -> String {
    transcript
        .entries
        .iter()
        .map(|entry| {
            let mut parts = vec![entry.heading()];
            if !entry.text.is_empty() {
                parts.push(entry.text.clone());
            }
            if entry.partial {
                parts.push(PARTIAL.to_owned());
            }
            parts.join("\n")
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn styled(text: impl Into<Cow<'static, str>>, style: Style) -> Line<'static> {
    Line::from(Span::styled(text, style))
}

fn entry_rows(entry: &Entry, width: u16, theme: &Theme) -> Vec<Line<'static>> {
    let heading = match entry.kind {
        EntryKind::User => theme.user,
        EntryKind::Answer | EntryKind::Summary => theme.heading,
        EntryKind::Reasoning => theme.thinking,
        EntryKind::Tool { failed: false } => theme.tool_dim,
        EntryKind::Tool { failed: true } => theme.error,
    };
    let mut rows = WrappedRows::new(vec![styled(entry.heading(), heading)], 0, width).lines();
    rows.extend(match entry.kind {
        EntryKind::User | EntryKind::Tool { .. } => literal_body(&entry.text, width).0,
        EntryKind::Answer | EntryKind::Summary => markdown(&entry.text, theme.assistant, width),
        EntryKind::Reasoning => markdown(&entry.text, theme.thinking, width),
    });
    if entry.partial {
        rows.push(styled(PARTIAL, theme.status_notice));
    }
    rows.push(Line::default());
    rows
}

fn markdown(text: &str, style: Style, width: u16) -> Vec<Line<'static>> {
    text_to_rows(text, style, width, Vec::new()).0.lines
}
