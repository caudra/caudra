//! The transcript row a hook's delivery draws: one header naming the hook, then
//! the text it gave the model. A click anywhere on the row opens `/hooks` on it.

use caudra_providers::AutomationEventOrigin;
use ratatui::text::{Line, Span};

use crate::components::code_view::WrappedRows;
use crate::components::escape_terminal_controls;
use crate::components::task_card::markdown_body;
use crate::markdown::LinkMap;
use crate::theme;

pub(crate) const HOOK_LABEL: &str = "Hook ";
pub(crate) const OPEN_HOOKS: &str = " \u{b7} open /hooks";

pub(crate) fn row(
    origin: &AutomationEventOrigin,
    text: &str,
    width: u16,
) -> (Vec<Line<'static>>, LinkMap) {
    let t = theme::current();
    let heading = Line::from(vec![
        Span::styled(HOOK_LABEL, t.tool_dim),
        Span::styled(escape_terminal_controls(&origin.automation), t.tool_prefix),
        Span::styled(OPEN_HOOKS, t.accent),
    ]);
    let mut lines = WrappedRows::new(vec![heading], 0, width).lines();
    let mut links = LinkMap::none_for(&lines);
    if !text.trim().is_empty() {
        lines.push(Line::default());
        links.rows.push(Vec::new());
        let (body, body_links) = markdown_body(text.trim(), width);
        lines.extend(body);
        links.rows.extend(body_links.rows);
    }
    (lines, links)
}
