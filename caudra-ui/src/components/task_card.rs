use caudra_agent::{TaskCard, ToolOutput, format_settled_duration};
use caudra_providers::TaskEventOrigin;
use caudra_storage::background::{JobKind, JobOwner};
use ratatui::{
    style::Style,
    text::{Line, Span},
};
use std::time::Duration;

use crate::{
    components::{
        code_view::{
            RowTarget, WrappedRows, body_window, highlighted_body, laid_out, plain_body,
            truncation_line,
        },
        command_text::{command_lines, overlay},
        escape_terminal_controls, format_compact,
        tool_display::task_details,
    },
    markdown::{LinkMap, text_to_wrapped},
    theme,
};

const INDENT: &str = "  ";
const LABEL_WIDTH: usize = 8;
const SEPARATOR: &str = " · ";
const BACKGROUND_BADGE: &str = " [background]";
const OPEN_CHAT: &str = " · open chat";
pub(crate) const COMMAND_LABEL: &str = "Command";
const SHELL_COMMAND_PREFIX: &str = "Command:\n";
const SHELL_LANGUAGE: &str = "bash";
const MIN_COMMAND_FENCE_LENGTH: usize = 3;
const LINE_BREAK: char = '\n';
/// How a line break inside a command reads on its one row.
const ESCAPED_LINE_BREAK: &str = "\\n";
/// The most text [`literal_code`] colours. Colouring is a parse on the UI
/// thread at about 4-5 µs a byte, so longer text is drawn plain rather than
/// stalling the frame that first shows it.
const MAX_HIGHLIGHTED_BYTES: usize = 8 * 1024;
const SUCCEEDED_STATE: &str = "succeeded";
const CANCELLED_STATE: &str = "cancelled";
pub(crate) const QUESTION_WAITING: &str = "waiting for your answer";
const QUESTION_ANSWERED: &str = "answered";
const QUESTION_WITHDRAWN: &str = "withdrawn";
const BROWSER_WAITING: &str = "waiting for you to hand the tab back";
const QUESTION_DELIVERY_LEAD: &str = "Question";

pub(crate) fn is_shell_delivery(origin: &TaskEventOrigin, text: &str) -> bool {
    text.starts_with(&format!("Shell {}:", origin.task_id))
}

/// Whether a delivery comes from an agent task, whose chat it can open.
pub(crate) fn opens_chat(origin: &TaskEventOrigin, text: &str) -> bool {
    !is_shell_delivery(origin, text)
        && !text.starts_with(&format!("{QUESTION_DELIVERY_LEAD} {}:", origin.task_id))
}

pub(crate) fn literal_body(text: &str, width: u16) -> (Vec<Line<'static>>, LinkMap) {
    let (lines, _) = plain_body(&escaped(text), body_width(width));
    let lines = indented(lines);
    let links = LinkMap::none_for(&lines);
    (lines, links)
}

/// [`literal_body`] coloured as `language`, or plain past
/// [`MAX_HIGHLIGHTED_BYTES`].
pub(crate) fn literal_code(text: &str, language: &str, width: u16) -> Vec<Line<'static>> {
    let body = escaped(text);
    let width = body_width(width);
    let lines = if text.len() > MAX_HIGHLIGHTED_BYTES {
        plain_body(&body, width).0
    } else {
        highlighted_body(&body, language, width)
    };
    indented(lines)
}

/// A shell command drawn by [`literal_code`], laid out for reading.
pub(crate) fn literal_command(command: &str, width: u16) -> Vec<Line<'static>> {
    let laid_out = laid_out(SHELL_LANGUAGE, command);
    literal_code(
        laid_out.as_deref().unwrap_or(command),
        SHELL_LANGUAGE,
        width,
    )
}

fn escaped(text: &str) -> String {
    text.lines()
        .map(escape_terminal_controls)
        .collect::<Vec<_>>()
        .join("\n")
}

fn body_width(width: u16) -> u16 {
    width.saturating_sub(INDENT.len() as u16).max(1)
}

fn indented(mut lines: Vec<Line<'static>>) -> Vec<Line<'static>> {
    let style = theme::current().tool;
    for line in &mut lines {
        line.style = style;
        line.spans.insert(0, Span::raw(INDENT));
    }
    lines
}

pub(crate) fn details(task: &TaskCard, width: u16) -> (Vec<Line<'static>>, LinkMap) {
    match task.kind {
        JobKind::Agent => markdown_body(&task_details(task), width),
        JobKind::Shell | JobKind::Question | JobKind::BrowserWait => {
            literal_body(&task_details(task), width)
        }
    }
}

/// A job's state as the user reads it: a deferred question is waiting on
/// them, then answered or withdrawn, rather than running or done.
pub(crate) fn shown_state(task: &TaskCard) -> &str {
    match (&task.kind, task.state.as_str()) {
        (JobKind::Question, _) if task.active() => QUESTION_WAITING,
        (JobKind::Question, SUCCEEDED_STATE) => QUESTION_ANSWERED,
        (JobKind::Question, CANCELLED_STATE) => QUESTION_WITHDRAWN,
        (JobKind::BrowserWait, _) if task.active() => BROWSER_WAITING,
        (_, state) => state,
    }
}

/// A job's facts, naming its command only where `script`, the code the card
/// holding this job already drew, is not that same command. A receipt saved
/// without metadata still carries its command as the label.
fn shell_facts(task: &TaskCard, script: Option<&str>) -> Vec<Line<'static>> {
    if task.kind != JobKind::Shell {
        return Vec::new();
    }
    let t = theme::current();
    let command = task
        .shell
        .as_ref()
        .map_or(task.label.as_str(), |shell| shell.command.as_str());
    let mut facts = Vec::new();
    if !repeats_script(command, script) {
        facts.push(command_fact(command));
    }
    if let Some(shell) = &task.shell {
        let owner = match task.owner {
            JobOwner::Main => "main chat",
            JobOwner::Child { .. } => "agent task",
        };
        facts.extend([
            fact("Owner", owner, t.tool),
            fact("Workdir", &shell.workdir, t.tool),
            fact(
                "Timeout",
                &format_settled_duration(Duration::from_millis(shell.timeout_ms)),
                t.tool,
            ),
        ]);
    }
    facts
}

fn repeats_script(command: &str, script: Option<&str>) -> bool {
    script.is_some_and(|script| script.trim_end() == command.trim_end())
}

pub(crate) fn markdown_body(text: &str, width: u16) -> (Vec<Line<'static>>, LinkMap) {
    let (mut painted, _) = text_to_wrapped(
        &escaped(text),
        theme::current().assistant,
        body_width(width),
        caudra_markdown::render::TOOL_OUTPUT_MAX_LINE_BYTES,
    );
    for (line, links) in painted.lines.iter_mut().zip(&mut painted.links.rows) {
        line.spans.insert(0, Span::raw(INDENT));
        links.insert(0, None);
    }
    (painted.lines, painted.links)
}

pub(crate) fn delivery(
    origin: &TaskEventOrigin,
    text: &str,
    width: u16,
) -> (Vec<Line<'static>>, LinkMap) {
    let t = theme::current();
    let (heading, body) = text.split_once('\n').unwrap_or((text, ""));
    let heading = if heading.trim().is_empty() {
        format!("Task {}", origin.task_id)
    } else {
        escape_terminal_controls(heading)
    };
    let mut spans = match heading.rsplit_once(": ") {
        Some((label, state)) => vec![
            Span::styled(format!("{label}: "), t.tool_prefix),
            Span::styled(
                state.to_owned(),
                match state.trim_end_matches('.') {
                    "success" | QUESTION_ANSWERED => t.tool_success,
                    "failure" => t.tool_error,
                    "blocked" => t.tool_warning,
                    _ => t.tool_dim,
                },
            ),
        ],
        None => vec![Span::styled(heading, t.tool_prefix)],
    };
    let shell = is_shell_delivery(origin, text);
    if opens_chat(origin, text) {
        spans.push(Span::styled(OPEN_CHAT, t.accent));
    }
    let mut lines = WrappedRows::new(vec![Line::from(spans)], 0, width).lines();
    let mut links = LinkMap::none_for(&lines);
    if !body.trim().is_empty() {
        lines.push(Line::default());
        links.rows.push(Vec::new());
        let (body, body_links) = if shell {
            shell_delivery_body(body.trim(), width)
        } else {
            markdown_body(body.trim(), width)
        };
        lines.extend(body);
        links.rows.extend(body_links.rows);
    }
    (lines, links)
}

fn shell_delivery_body(body: &str, width: u16) -> (Vec<Line<'static>>, LinkMap) {
    let Some((command, output)) = shell_delivery_command(body) else {
        return literal_body(body, width);
    };
    let (mut lines, _) = literal_body(SHELL_COMMAND_PREFIX, width);
    lines.extend(literal_command(command, width));
    if command.lines().next_back() == Some("") {
        lines.extend(indented(vec![Line::default()]));
    }
    if !output.is_empty() {
        lines.extend(indented(vec![Line::default()]));
        lines.extend(literal_body(output, width).0);
    }
    let links = LinkMap::none_for(&lines);
    (lines, links)
}

fn shell_delivery_command(body: &str) -> Option<(&str, &str)> {
    let (opening, fenced) = body.strip_prefix(SHELL_COMMAND_PREFIX)?.split_once('\n')?;
    let fence = opening.strip_suffix(SHELL_LANGUAGE)?;
    if fence.len() < MIN_COMMAND_FENCE_LENGTH || !fence.bytes().all(|byte| byte == b'`') {
        return None;
    }
    let (command, rest) = fenced.split_once(&format!("\n{fence}"))?;
    let output = if rest.is_empty() {
        rest
    } else {
        rest.strip_prefix("\n\n")?
    };
    Some((command, output))
}

/// `script` is the code the card holding these jobs already drew, which a
/// shell job whose command it is does not repeat.
pub(crate) fn render(
    tasks: &[TaskCard],
    script: Option<&str>,
    budget: usize,
    width: u16,
) -> (Vec<Line<'static>>, Vec<Option<RowTarget>>, bool, LinkMap) {
    let t = theme::current();
    let mut lines = Vec::new();
    let mut rows = Vec::new();
    let mut truncated = false;
    let mut links = LinkMap::default();
    for (index, task) in tasks.iter().enumerate() {
        if index > 0 {
            if lines.len() >= budget {
                lines.push(truncation_line(tasks.len() - index));
                rows.push(None);
                truncated = true;
                break;
            }
            lines.push(Line::default());
            rows.push(None);
        }
        let title = match task.kind {
            JobKind::Agent | JobKind::Question | JobKind::BrowserWait => &task.label,
            JobKind::Shell => &task.task_id,
        };
        let mut heading = vec![
            Span::styled(escape_terminal_controls(title), t.tool_prefix),
            Span::styled(SEPARATOR, t.tool_dim),
            Span::styled(
                escape_terminal_controls(shown_state(task)),
                status_style(&task.state),
            ),
        ];
        let question = task.kind == JobKind::Question;
        if task.background && !question {
            heading.push(Span::styled(BACKGROUND_BADGE, t.accent));
        }
        let mut identity = WrappedRows::new(vec![Line::from(heading)], 0, width).lines();
        if task.kind == JobKind::Agent {
            let mut task_line = fact("Task", &task.task_id, t.tool);
            task_line.spans.push(Span::styled(OPEN_CHAT, t.accent));
            identity.extend(WrappedRows::new(vec![task_line], 1, width).lines());
        }
        let (label, value) = match question {
            true => ("Question", &task.task_id),
            false => ("Mode", &task.mode),
        };
        identity.extend(WrappedRows::new(vec![fact(label, value, t.tool)], 1, width).lines());
        let mut body = shell_facts(task, script);
        if let Some(duration) = task.duration() {
            body.push(fact("Duration", &format_settled_duration(duration), t.tool));
        }
        if let Some(tokens) = task
            .result
            .as_ref()
            .and_then(|result| result.get("tokens_used")?.as_u64())
        {
            body.push(fact(
                "Usage",
                &format!("{} tokens", format_compact(tokens)),
                t.tool,
            ));
        }
        let mut body = WrappedRows::new(body, 0, width).lines();
        let mut body_links = LinkMap::none_for(&body);
        let details = task_details(task);
        if !details.trim().is_empty() {
            let section = match task.state.as_str() {
                "blocked" => "Blocked",
                "failed" => "Error",
                _ if task.result.is_some() || task.result_preview.is_some() => "Result",
                _ => "Update",
            };
            body.push(Line::default());
            body_links.rows.push(Vec::new());
            let heading = WrappedRows::new(
                vec![Line::styled(section, status_style(&task.state))],
                0,
                width,
            )
            .lines();
            body_links.rows.extend(LinkMap::none_for(&heading).rows);
            body.extend(heading);
            let (details, detail_links) = self::details(task, width);
            body.extend(details);
            body_links.rows.extend(detail_links.rows);
        }
        let room = budget.saturating_sub(lines.len() + identity.len());
        let (shown, hidden) = body_window(body.len(), room);
        lines.extend(identity);
        links
            .rows
            .extend(LinkMap::none_for(&lines[links.rows.len()..]).rows);
        lines.extend(body.into_iter().take(shown));
        links.rows.extend(body_links.rows.into_iter().take(shown));
        if hidden > 0 {
            lines.push(truncation_line(hidden));
            truncated = true;
        }
        rows.resize(
            lines.len(),
            (task.kind == JobKind::Agent).then_some(RowTarget::Item(index)),
        );
    }
    links
        .rows
        .extend(LinkMap::none_for(&lines[links.rows.len()..]).rows);
    (lines, rows, truncated, links)
}

pub(crate) fn fact(label: &str, value: &str, style: Style) -> Line<'static> {
    labelled(
        label,
        vec![Span::styled(escape_terminal_controls(value), style)],
    )
}

fn labelled(label: &str, value: Vec<Span<'static>>) -> Line<'static> {
    let mut spans = vec![Span::styled(
        format!("{INDENT}{label:<LABEL_WIDTH$}  "),
        theme::current().tool_dim,
    )];
    spans.extend(value);
    Line::from(spans)
}

/// A job's command on its one row, coloured as shell. Each line is escaped
/// on its own and the breaks between them drawn as `\n`, so the row reads as
/// the escaped command always has, and one highlighter colours them all so a
/// heredoc body keeps its language.
fn command_fact(command: &str) -> Line<'static> {
    let style = theme::current().tool;
    let lines: Vec<String> = command
        .split(LINE_BREAK)
        .map(escape_terminal_controls)
        .collect();
    let value = command_lines(&lines)
        .into_iter()
        .enumerate()
        .flat_map(|(index, line)| {
            let gap = (index > 0).then(|| Span::styled(ESCAPED_LINE_BREAK, style));
            gap.into_iter().chain(line)
        })
        .collect();
    labelled(COMMAND_LABEL, overlay(value, style))
}

pub(crate) fn status_style(state: &str) -> Style {
    let t = theme::current();
    match state {
        "completed" | "succeeded" => t.tool_success,
        "failed" | "interrupted" | "timed_out" | "indeterminate" => t.tool_error,
        "blocked" | "cancelled" | "cancelling" => t.tool_warning,
        "running" => t.accent,
        _ => t.tool_dim,
    }
}

fn task_count(output: &ToolOutput) -> usize {
    match output {
        ToolOutput::Tasks(tasks) => tasks.len(),
        ToolOutput::Batch { entries, .. } => entries
            .iter()
            .filter_map(|entry| entry.output.as_ref())
            .map(task_count)
            .sum(),
        _ => 0,
    }
}

pub(crate) fn target_index(output: &ToolOutput, target: RowTarget) -> Option<usize> {
    match output {
        ToolOutput::Tasks(tasks) => (target.index() < tasks.len()).then_some(target.index()),
        ToolOutput::Batch { entries, .. } => {
            let child = target.index();
            let output = entries.get(child)?.output.as_ref()?;
            let task = match target {
                RowTarget::Task { task, .. } => task,
                RowTarget::Item(_) if task_count(output) == 1 => 0,
                _ => return None,
            };
            Some(
                entries[..child]
                    .iter()
                    .filter_map(|entry| entry.output.as_ref())
                    .map(task_count)
                    .sum::<usize>()
                    + task,
            )
        }
        _ => None,
    }
}

pub(crate) fn task_at(output: &ToolOutput, mut index: usize) -> Option<&TaskCard> {
    match output {
        ToolOutput::Tasks(tasks) => tasks.get(index),
        ToolOutput::Batch { entries, .. } => {
            for output in entries.iter().filter_map(|entry| entry.output.as_ref()) {
                let count = task_count(output);
                if index < count {
                    return task_at(output, index);
                }
                index -= count;
            }
            None
        }
        _ => None,
    }
}

/// Every task card `output` holds, a batch's children included.
pub(crate) fn for_each_card(output: &ToolOutput, visit: &mut impl FnMut(&TaskCard)) {
    match output {
        ToolOutput::Tasks(tasks) => tasks.iter().for_each(&mut *visit),
        ToolOutput::Batch { entries, .. } => {
            for output in entries.iter().filter_map(|entry| entry.output.as_ref()) {
                for_each_card(output, visit);
            }
        }
        _ => {}
    }
}

pub(crate) fn contains_invocation(output: &ToolOutput, invocation: &str) -> bool {
    match output {
        ToolOutput::Tasks(tasks) => tasks.iter().any(|task| task.invocation_id == invocation),
        ToolOutput::Batch { entries, .. } => entries.iter().any(|entry| {
            entry
                .output
                .as_ref()
                .is_some_and(|output| contains_invocation(output, invocation))
        }),
        _ => false,
    }
}

pub(crate) fn find_call<'a>(output: &'a ToolOutput, call_id: &str) -> Option<&'a TaskCard> {
    match output {
        ToolOutput::Tasks(tasks) => tasks.iter().find(|task| task.call_id == call_id),
        ToolOutput::Batch { entries, .. } => entries
            .iter()
            .filter_map(|entry| entry.output.as_ref())
            .find_map(|output| find_call(output, call_id)),
        _ => None,
    }
}

pub(crate) fn has_active(output: &ToolOutput) -> bool {
    match output {
        ToolOutput::Tasks(tasks) => tasks.iter().any(TaskCard::active),
        ToolOutput::Batch { entries, .. } => entries
            .iter()
            .any(|entry| entry.output.as_ref().is_some_and(has_active)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BACKGROUND_BADGE, COMMAND_LABEL, LINE_BREAK, MAX_HIGHLIGHTED_BYTES, OPEN_CHAT,
        command_fact, delivery, fact, literal_body, literal_code, markdown_body, render,
        shell_delivery_body, shell_delivery_command,
    };
    use std::path::Path;

    use crate::chat::{TEST_ROOT, history_to_display};
    use crate::components::command_text::deferring;
    use crate::components::command_text::tests::{
        NOT_TOLD_APART, colour_of, coloured, syntax_colour,
    };
    use crate::components::{DisplayRole, code_view::RowTarget, escape_terminal_controls};
    use crate::theme;
    use caudra_agent::{History, TaskCard};
    use caudra_providers::{Message, TaskEventOrigin};
    use caudra_storage::background::{JobKind, ShellJobMetadata};
    use ratatui::{
        style::{Modifier, Style},
        text::Line,
    };
    use serde_json::{Value, json};
    use std::collections::HashSet;
    use std::slice;
    use test_case::test_case;

    const LINK: &str = "https://example.com/task";
    const MARKDOWN: &str = "# Findings\n\n**Strong** and `code` with [docs](https://example.com/task).\n\n- first\n- second\n\n```rust\nlet value = 1;\n```\n\n| Name | Value |\n| --- | --- |\n| a | b |";
    const RUST_SIGNATURE: &str = "TransferSession::preview(&self, path: &WorkspacePath, cancel: &CancelToken) -> Result<TransferPreview, TransferError>";
    const INLINE_TYPE: &str = "Option<FilePreview>";
    const CODE: &str = "fn preview<T>() -> Option<T> { None }";
    const LITERAL_ENTITIES: &str = "&lt;literal&gt;";
    const SHELL_ID: &str = "shell-4";
    const SHELL_COMMAND: &str = "cargo nextest run -p caudra-ui --no-fail-fast";
    const COMMAND_WORD: &str = "nextest";
    const OTHER_SCRIPT: &str = "printf other";
    const RUNNING: &str = "running";
    const TIMEOUT_MS: u64 = 1_200_000;
    const SHELL: &str = "bash";
    const COLOUR_THEME: &str = "dracula";
    const NARROW_WIDTH: u16 = 24;
    const WIDE_WIDTH: u16 = 120;
    const COLOURED_COMMAND: &str = "echo \"done\" | grep -c done > out.txt";
    const HEREDOC_COMMAND: &str = "cat <<'EOF' > notes.txt\nfirst \"line\"\nEOF";
    const TWO_LINE_COMMAND: &str = "cd src # then build\nmake test";
    const FIRST_PROGRAM: &str = "cd";
    const SECOND_PROGRAM: &str = "make";
    const SAME_TEXT: &str = "colouring changes neither the text nor where it breaks";
    const COLOURED: &str = "a command within the budget is coloured";
    const PLAIN: &str = "a command past the budget is drawn plain";
    const SHELL_OUTPUT: &str = "stdout tail:\necho \"not a command\" | cat\n\n```bash\n**literal** `code`\n```\nstderr tail:\n[link](https://example.com/task)\n[shell status: exit code 0]";
    const FENCED_COMMAND: &str = "cat <<'EOF'\n\n```\n````\nEOF";

    fn text(lines: &[Line<'_>]) -> String {
        lines
            .iter()
            .map(Line::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn task(output: Value) -> TaskCard {
        serde_json::from_value(json!({
            "task_id": "readable-task", "invocation_id": "invocation", "call_id": "call",
            "root_call_id": "call", "label": "Inspect", "state": "succeeded", "mode": "build",
            "background": false, "generation": 1, "created_at": 1, "updated_at": 2,
            "result": {"output": output, "duration_ms": 2000, "tokens_used": 1000}
        }))
        .unwrap()
    }

    #[test_case(32; "narrow")]
    #[test_case(80; "wide")]
    fn markdown_layout_keeps_styles_links_and_width(width: u16) {
        let (lines, links) = markdown_body(MARKDOWN, width);
        let shown = text(&lines);
        assert!(!shown.contains("**Strong**"));
        assert!(!shown.contains("```rust"));
        assert!(shown.contains("let value = 1;"));
        assert!(lines.iter().all(|line| line.width() <= width as usize));
        assert!(lines.iter().flat_map(|line| &line.spans).any(
            |span| span.content == "Strong" && span.style.add_modifier.contains(Modifier::BOLD)
        ));
        assert!(links.is_aligned(&lines));
        assert!(
            links
                .rows
                .iter()
                .flatten()
                .any(|link| link.as_deref() == Some(LINK))
        );
    }

    #[test_case(32; "narrow")]
    #[test_case(80; "wide")]
    fn task_budget_counts_markdown_rows_and_preserves_targets(width: u16) {
        let task = task(json!(MARKDOWN));
        let (all, _, _, _) = render(slice::from_ref(&task), None, usize::MAX, width);
        let budget = all.len() - 2;
        let (lines, targets, truncated, links) = render(&[task], None, budget, width);
        assert!(truncated);
        assert_eq!(lines.len(), budget);
        assert!(links.is_aligned(&lines));
        assert_eq!(targets, vec![Some(RowTarget::Item(0)); lines.len()]);
        assert!(text(&lines).contains("Duration"));
        assert!(text(&lines).contains("Usage"));
    }

    #[test_case(true; "structured_result")]
    #[test_case(false; "report")]
    fn results_and_reports_keep_markdown_distinct_from_json(structured: bool) {
        const LITERAL: &str = "**literal**";
        let mut task = task(json!({"note": LITERAL}));
        if !structured {
            task.result = None;
            task.reports = vec!["**report**".into()];
        }
        let (lines, _, _, _) = render(slice::from_ref(&task), None, usize::MAX, 80);
        let shown = text(&lines);
        if structured {
            assert!(shown.contains(LITERAL));
            assert!(!shown.contains("```"));
        } else {
            assert!(shown.contains("report"));
            assert!(!shown.contains("**report**"));
        }
    }

    #[test_case(32; "wrapped_heading")]
    #[test_case(80; "unwrapped_heading")]
    fn delivery_keeps_attribution_and_markdown_links(width: u16) {
        let origin = TaskEventOrigin {
            task_id: "readable-task".into(),
            invocation_id: "private-invocation".into(),
            event_id: "private-event".into(),
        };
        let (lines, links) = delivery(
            &origin,
            &format!("Task readable-task: success.\n\n{MARKDOWN}"),
            width,
        );
        let shown = text(&lines);
        assert!(shown.contains("open chat"));
        assert!(!shown.contains("private-"));
        assert!(!shown.contains("**Strong**"));
        assert!(links.is_aligned(&lines));
        assert!(
            links
                .rows
                .iter()
                .flatten()
                .any(|link| link.as_deref() == Some(LINK))
        );
    }

    #[test_case("\u{1b}[31m**red**\u{7}"; "terminal_controls")]
    #[test_case("# café 界\n\n**résumé**"; "unicode")]
    fn markdown_is_terminal_safe(input: &str) {
        let (lines, links) = markdown_body(input, 24);
        assert!(lines.iter().all(|line| {
            line.spans
                .iter()
                .all(|span| !span.content.chars().any(char::is_control))
        }));
        assert!(links.is_aligned(&lines));
    }

    #[test_case(false; "live")]
    #[test_case(true; "restored")]
    fn task_delivery_preserves_rust_syntax_and_literal_entities(restored: bool) {
        let origin = TaskEventOrigin {
            task_id: "readable-task".into(),
            invocation_id: "private-invocation".into(),
            event_id: "private-event".into(),
        };
        let source = format!(
            "Task readable-task: report.\n\n**API**: {RUST_SIGNATURE}\n\n`{INLINE_TYPE}` & `{LITERAL_ENTITIES}`\n\n```rust\n{CODE}\n```\n\n[docs]({LINK})"
        );
        let items = History::new(vec![Message::task_observation(
            source.clone(),
            origin.clone(),
        )])
        .into_items();
        let items = if restored {
            serde_json::from_slice(&serde_json::to_vec(&items).unwrap()).unwrap()
        } else {
            items
        };
        let (messages, pending) = history_to_display(
            &items,
            &Default::default(),
            &Default::default(),
            false,
            Path::new(TEST_ROOT),
        );
        assert!(pending.is_empty());
        assert_eq!(messages.len(), 1);
        let message = &messages[0];
        assert_eq!(message.text, source);
        let DisplayRole::TaskDelivery(actual_origin) = &message.role else {
            panic!("expected attributed task delivery");
        };
        assert_eq!(actual_origin.as_ref(), &origin);
        let (lines, links) = delivery(actual_origin, &message.text, 200);
        let shown = text(&lines);
        for expected in [
            RUST_SIGNATURE,
            INLINE_TYPE,
            CODE,
            LITERAL_ENTITIES,
            "open chat",
        ] {
            assert!(shown.contains(expected), "missing {expected}: {shown}");
        }
        assert!(!shown.contains("**API**"));
        assert!(!shown.contains("private-"));
        assert!(links.is_aligned(&lines));
        assert!(
            links
                .rows
                .iter()
                .flatten()
                .any(|link| link.as_deref() == Some(LINK))
        );
    }

    #[test_case(false, true; "card")]
    #[test_case(true, true; "delivery")]
    #[test_case(true, false; "legacy_delivery")]
    fn shell_output_is_literal_without_chat_or_link_targets(delivered: bool, command: bool) {
        const OUTPUT: &str = "**literal** `code` [link](https://example.com/task)";
        const COMMAND: &str =
            "printf '**literal** `code`'\nprintf '[link](https://example.com/task)'";
        let mut card = task(json!(OUTPUT));
        card.kind = JobKind::Shell;
        card.shell = Some(Box::new(ShellJobMetadata {
            call_id: card.call_id.clone(),
            root_call_id: card.root_call_id.clone(),
            command: COMMAND.into(),
            workdir: ".".into(),
            timeout_ms: 120_000,
            mode: "build".into(),
            eta: None,
        }));
        let (lines, links) = if delivered {
            let origin = TaskEventOrigin {
                task_id: card.task_id.clone(),
                invocation_id: card.invocation_id.clone(),
                event_id: "event".into(),
            };
            let body = if command {
                format!("Command:\n```bash\n{COMMAND}\n```\n\n{OUTPUT}")
            } else {
                OUTPUT.into()
            };
            delivery(
                &origin,
                &format!("Shell {}: success.\n\n{body}", card.task_id),
                100,
            )
        } else {
            let (lines, targets, _, links) = render(&[card], None, usize::MAX, 100);
            assert!(targets.iter().all(Option::is_none));
            assert!(text(&lines).contains("Workdir"));
            assert!(text(&lines).contains("Timeout"));
            (lines, links)
        };
        assert!(text(&lines).contains(OUTPUT));
        if command {
            for line in COMMAND.lines() {
                assert!(text(&lines).contains(line));
            }
        }
        assert!(!text(&lines).contains("open chat"));
        assert!(links.is_aligned(&lines));
        assert!(links.rows.iter().flatten().all(Option::is_none));
    }

    #[test_case(COLOURED_COMMAND, "```", WIDE_WIDTH; "one_line")]
    #[test_case(HEREDOC_COMMAND, "```", WIDE_WIDTH; "heredoc")]
    #[test_case(FENCED_COMMAND, "`````", WIDE_WIDTH; "blank_lines_and_embedded_fences")]
    #[test_case("printf '\u{1b}[31mred\u{7}'", "```", WIDE_WIDTH; "terminal_controls")]
    #[test_case("echo '界 λ' | cat", "```", NARROW_WIDTH; "unicode")]
    #[test_case(COLOURED_COMMAND, "```", NARROW_WIDTH; "narrow_wrapping")]
    fn shell_delivery_highlights_only_the_command(command: &str, fence: &str, width: u16) {
        coloured();
        let body = format!("Command:\n{fence}bash\n{command}\n{fence}\n\n{SHELL_OUTPUT}");
        assert_eq!(shell_delivery_command(&body), Some((command, SHELL_OUTPUT)));
        let (lines, links) = shell_delivery_body(&body, width);
        let code = literal_code(command, SHELL, width);
        let (output, _) = literal_body(SHELL_OUTPUT, width);
        assert_eq!(&lines[1..1 + code.len()], code.as_slice());
        assert_eq!(&lines[lines.len() - output.len()..], output.as_slice());
        assert_eq!(lines.len(), code.len() + output.len() + 2);
        let colours: HashSet<_> = code
            .iter()
            .flat_map(|line| &line.spans)
            .filter_map(|span| span.style.fg)
            .collect();
        assert!(colours.len() > 1, "{COLOURED}");
        assert!(
            output
                .iter()
                .flat_map(|line| &line.spans)
                .all(|span| span.style.fg.is_none())
        );
        assert!(lines.iter().all(|line| line.width() <= width as usize));
        assert!(
            lines
                .iter()
                .flat_map(|line| &line.spans)
                .all(|span| { !span.content.chars().any(char::is_control) })
        );
        assert!(links.is_aligned(&lines));
        assert!(links.rows.iter().flatten().all(Option::is_none));
    }

    #[test_case("echo done\n", 1; "terminated_line")]
    #[test_case("echo done\n\n", 2; "trailing_blank_line")]
    #[test_case("echo done\n\n\n", 3; "trailing_blank_lines")]
    #[test_case("\necho done", 2; "leading_blank_line")]
    #[test_case("\n", 1; "blank_command")]
    fn shell_delivery_preserves_command_blank_lines(command: &str, rows: usize) {
        let body = format!("Command:\n```bash\n{command}\n```\n\n{SHELL_OUTPUT}");
        assert_eq!(shell_delivery_command(&body), Some((command, SHELL_OUTPUT)));
        let (lines, _) = shell_delivery_body(&body, WIDE_WIDTH);
        let (output, _) = literal_body(SHELL_OUTPUT, WIDE_WIDTH);
        assert_eq!(lines.len(), rows + output.len() + 2);
        let shown: Vec<_> = lines[1..1 + rows].iter().map(Line::to_string).collect();
        let expected: Vec<_> = command.lines().map(|line| format!("  {line}")).collect();
        assert_eq!(shown, expected);
    }

    #[test_case("Command:\necho done\n\noutput"; "legacy_unfenced_command")]
    #[test_case("stdout tail:\n```bash\necho done\n```"; "legacy_output")]
    #[test_case("Command:\n```bash\necho done"; "missing_closing_fence")]
    #[test_case("Command:\n```bash\necho done\n````\n\noutput"; "mismatched_closing_fence")]
    #[test_case("Command:\n```bash\necho done\n``` suffix\n\noutput"; "non_standalone_closing_fence")]
    #[test_case("Command:\n``bash\necho done\n``\n\noutput"; "short_fence")]
    #[test_case("Command:\n```rust\necho done\n```\n\noutput"; "wrong_language")]
    #[test_case("Command:\nabcdbash\necho done\nabcd\n\noutput"; "invalid_fence")]
    fn unfenced_or_malformed_shell_deliveries_remain_literal(body: &str) {
        assert_eq!(shell_delivery_command(body), None);
        let (lines, links) = shell_delivery_body(body, WIDE_WIDTH);
        assert_eq!(lines, literal_body(body, WIDE_WIDTH).0);
        assert!(links.is_aligned(&lines));
        assert!(links.rows.iter().flatten().all(Option::is_none));
    }

    #[test_case(false; "empty_output")]
    #[test_case(true; "whitespace_output")]
    fn fenced_shell_delivery_without_output_still_shows_command(whitespace: bool) {
        let output = if whitespace { " \n\t" } else { "" };
        let body = format!("Command:\n```bash\n{COLOURED_COMMAND}\n```\n\n{output}");
        let (lines, links) = shell_delivery_body(body.trim(), WIDE_WIDTH);
        assert_eq!(
            &lines[1..],
            literal_code(COLOURED_COMMAND, SHELL, WIDE_WIDTH)
        );
        assert!(links.is_aligned(&lines));
    }

    #[test_case(false; "within_budget")]
    #[test_case(true; "past_budget")]
    fn fenced_shell_delivery_keeps_highlighting_budget(past_budget: bool) {
        coloured();
        let command = if past_budget {
            format!("{COLOURED_COMMAND}\n{}", "#".repeat(MAX_HIGHLIGHTED_BYTES))
        } else {
            COLOURED_COMMAND.into()
        };
        let body = format!("Command:\n```bash\n{command}\n```\n\n{SHELL_OUTPUT}");
        let (lines, _) = shell_delivery_body(&body, WIDE_WIDTH);
        let code = literal_code(&command, SHELL, WIDE_WIDTH);
        assert_eq!(&lines[1..1 + code.len()], code.as_slice());
        let coloured = code
            .iter()
            .flat_map(|line| &line.spans)
            .any(|span| span.style.fg.is_some());
        assert_eq!(coloured, !past_budget);
    }

    fn shell_job(metadata: bool) -> TaskCard {
        let mut card = task(json!(""));
        card.kind = JobKind::Shell;
        card.task_id = SHELL_ID.into();
        card.label = SHELL_COMMAND.into();
        card.state = RUNNING.into();
        card.background = true;
        card.result = None;
        card.shell = metadata.then(|| {
            Box::new(ShellJobMetadata {
                call_id: card.call_id.clone(),
                root_call_id: card.root_call_id.clone(),
                command: SHELL_COMMAND.into(),
                workdir: ".".into(),
                timeout_ms: TIMEOUT_MS,
                mode: card.mode.clone(),
                eta: None,
            })
        });
        card
    }

    #[test_case(32, true, Some(SHELL_COMMAND), false; "narrow_script_is_the_command")]
    #[test_case(120, true, Some(SHELL_COMMAND), false; "wide_script_is_the_command")]
    #[test_case(32, true, None, true; "narrow_without_script")]
    #[test_case(120, true, None, true; "wide_without_script")]
    #[test_case(120, true, Some(OTHER_SCRIPT), true; "different_script")]
    #[test_case(120, false, Some(SHELL_COMMAND), false; "label_fallback_script_is_the_command")]
    #[test_case(120, false, None, true; "label_fallback_without_script")]
    fn shell_job_is_headed_by_its_id_and_names_its_command_once(
        width: u16,
        metadata: bool,
        script: Option<&str>,
        named: bool,
    ) {
        let (lines, _, _, links) = render(&[shell_job(metadata)], script, usize::MAX, width);
        let shown = text(&lines);
        assert_eq!(
            shown.matches(COMMAND_LABEL).count(),
            usize::from(named),
            "{shown}"
        );
        assert_eq!(
            shown.matches(COMMAND_WORD).count(),
            usize::from(named),
            "{shown}"
        );
        let heading = lines[0].to_string();
        for identity in [SHELL_ID, RUNNING, BACKGROUND_BADGE.trim()] {
            assert!(heading.contains(identity), "{shown}");
            assert_eq!(shown.matches(identity).count(), 1, "{shown}");
        }
        assert!(links.is_aligned(&lines));
    }

    #[test_case("cargo test"; "one_line")]
    #[test_case(HEREDOC_COMMAND; "heredoc")]
    #[test_case("printf '\u{1b}[31mred\u{7}'"; "terminal_controls")]
    #[test_case(SHELL_COMMAND; "wrapped_long_line")]
    fn literal_code_draws_the_rows_literal_body_draws(command: &str) {
        let (plain, _) = literal_body(command, NARROW_WIDTH);
        assert_eq!(
            text(&literal_code(command, SHELL, NARROW_WIDTH)),
            text(&plain),
            "{SAME_TEXT}"
        );
    }

    #[test_case(false; "within_budget")]
    #[test_case(true; "past_budget")]
    fn literal_code_colours_only_what_its_budget_covers(past_budget: bool) {
        theme::set(theme::load_by_name(COLOUR_THEME).unwrap());
        let command = match past_budget {
            true => format!("{COLOURED_COMMAND}\n{}", "#".repeat(MAX_HIGHLIGHTED_BYTES)),
            false => COLOURED_COMMAND.to_owned(),
        };
        let colours: HashSet<_> = literal_code(&command, SHELL, WIDE_WIDTH)
            .iter()
            .flat_map(|line| &line.spans)
            .filter_map(|span| span.style.fg)
            .collect();
        match past_budget {
            true => assert!(colours.is_empty(), "{PLAIN}"),
            false => assert!(colours.len() > 1, "{COLOURED}"),
        }
    }

    #[test_case(SHELL_COMMAND; "one_line")]
    #[test_case(HEREDOC_COMMAND; "heredoc")]
    #[test_case("printf '\u{1b}[31mred\u{7}'\t&& echo\r\ndone\n"; "terminal_controls")]
    fn the_command_row_reads_as_the_escaped_command(command: &str) {
        coloured();
        let row = command_fact(command);
        assert_eq!(
            row.to_string(),
            fact(COMMAND_LABEL, command, Style::default()).to_string(),
            "{SAME_TEXT}"
        );
        assert!(
            row.spans
                .iter()
                .all(|span| !span.content.chars().any(char::is_control)),
            "{SAME_TEXT}"
        );
    }

    #[test_case(NARROW_WIDTH; "narrow")]
    #[test_case(WIDE_WIDTH; "wide")]
    fn colouring_the_command_row_keeps_where_it_breaks(width: u16) {
        coloured();
        let job = shell_job(true);
        let ((plain, ..), _) = deferring(|| render(slice::from_ref(&job), None, usize::MAX, width));
        let (lines, ..) = render(slice::from_ref(&job), None, usize::MAX, width);
        assert_eq!(text(&lines), text(&plain), "{SAME_TEXT}");
        assert_ne!(lines, plain, "{COLOURED}");
    }

    /// Coloured as the one row it is drawn on, the second line would read as
    /// part of the first one's comment.
    #[test]
    fn each_line_of_the_command_row_is_coloured_from_its_start() {
        coloured();
        let (first, second) = TWO_LINE_COMMAND.split_once(LINE_BREAK).unwrap();
        let as_command = syntax_colour(SHELL, second, SECOND_PROGRAM);
        let as_comment = syntax_colour(
            SHELL,
            &escape_terminal_controls(TWO_LINE_COMMAND),
            SECOND_PROGRAM,
        );
        assert_ne!(as_command, as_comment, "{NOT_TOLD_APART}");
        let row = command_fact(TWO_LINE_COMMAND);
        let value = &row.spans[1..];
        assert_eq!(
            colour_of(value, FIRST_PROGRAM),
            syntax_colour(SHELL, first, FIRST_PROGRAM),
            "{COLOURED}"
        );
        assert_eq!(colour_of(value, SECOND_PROGRAM), as_command, "{COLOURED}");
    }

    #[test_case(false; "without_script")]
    #[test_case(true; "script_matching_label")]
    fn agent_task_keeps_its_label_heading_and_chat_row(script: bool) {
        let task = task(json!(""));
        let script = script.then_some(task.label.as_str());
        let (lines, _, _, _) = render(slice::from_ref(&task), script, usize::MAX, 80);
        let shown = text(&lines);
        assert!(lines[0].to_string().starts_with(&task.label), "{shown}");
        assert_eq!(shown.matches(&task.task_id).count(), 1, "{shown}");
        assert!(shown.contains(OPEN_CHAT), "{shown}");
        assert!(!shown.contains(COMMAND_LABEL), "{shown}");
    }
}
