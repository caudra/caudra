//! How a plain tab shows a key: its row, with the value the global file writes or its default,
//! and its info pane. What each key takes lives in [`caudra_config::settings`].

use std::ops::Range;

use caudra_config::ConfigField;
use caudra_config::settings::{
    ApplyTiming, FieldKind, LIST_ITEM_SEPARATOR, current_choice, key_path, written_text,
};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use toml_edit::{Array, Item};
use unicode_width::UnicodeWidthStr;

use crate::components::{escape_terminal_controls, hover_style};
use crate::theme::Theme;

const DEFAULT_SUFFIX: &str = " (default)";
const NAME_GAP: usize = 2;
const CHIP_GAP: &str = "  ";
const EMPTY_LIST: &str = "[]";
const DEFAULT_PREFIX: &str = "Default: ";
const CHOICES_PREFIX: &str = "Choices: ";
const ENV_PREFIX: &str = "Environment variable: ";
const MIN_PREFIX: &str = "Minimum: ";
const MAX_PREFIX: &str = "Maximum: ";
const APPLIES_PREFIX: &str = "Applies ";
const WRITTEN: &str = "Set in the global caudra.toml. d resets it to the default.";
const NOT_WRITTEN: &str = "Not set, so the default applies.";
const PROJECT_MARK: &str = "  project";
pub(super) const DOCS_BADGE: &str = "[?]";
pub(super) const DOCS_BADGE_GAP: &str = " ";
pub(super) const OVERRIDDEN: &str =
    "This project's .caudra/caudra.toml sets this key too, and its value wins here.";
const SENTENCE_END: &str = ".";

/// A key row: its name, then what it holds. A choice key lists every choice, with the columns
/// each spans from the row's start, so a click picks one.
pub(super) struct FieldRow {
    pub(super) spans: Vec<Span<'static>>,
    pub(super) chips: Vec<(Range<u16>, &'static str)>,
}

pub(super) fn field_row(
    field: &ConfigField,
    written: Option<&Item>,
    overridden: bool,
    name_cols: usize,
    theme: &Theme,
) -> FieldRow {
    let name = format!("{:<width$}", field.name, width = name_cols + NAME_GAP);
    let mut spans = vec![Span::raw(name)];
    let mut chips = Vec::new();
    match (FieldKind::of(field), written) {
        (Some(FieldKind::Choice), _) => {
            let current = current_choice(field, written);
            for (index, choice) in field.choices.iter().copied().enumerate() {
                if index > 0 {
                    spans.push(Span::raw(CHIP_GAP));
                }
                let style = match current == Some(choice) {
                    true => theme
                        .accent
                        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
                    false => theme.tool_dim,
                };
                let start = spans_width(&spans);
                spans.push(Span::styled(choice, style));
                chips.push((start..spans_width(&spans), choice));
            }
            if written.is_none() {
                spans.push(Span::styled(DEFAULT_SUFFIX, theme.tool_dim));
            }
        }
        (_, Some(item)) => spans.push(Span::styled(
            escape_terminal_controls(&shown_value(item)),
            theme.accent,
        )),
        (_, None) => {
            spans.push(Span::styled(field.default.format_default(), theme.tool_dim));
            spans.push(Span::styled(DEFAULT_SUFFIX, theme.tool_dim));
        }
    }
    if overridden {
        spans.push(Span::styled(PROJECT_MARK, theme.tool_warning));
    }
    FieldRow { spans, chips }
}

fn shown_value(item: &Item) -> String {
    match item.as_array().is_some_and(Array::is_empty) {
        true => EMPTY_LIST.to_owned(),
        false => written_text(item),
    }
}

fn spans_width(spans: &[Span]) -> u16 {
    let width: usize = spans.iter().map(|span| span.content.width()).sum();
    u16::try_from(width).unwrap_or(u16::MAX)
}

/// What the info pane says about a key besides its metadata.
pub(super) struct FieldState<'a> {
    pub(super) written: Option<&'a Item>,
    pub(super) overridden: bool,
    pub(super) timing: ApplyTiming,
    pub(super) badge_hovered: bool,
}

/// The key's path with its docs badge first, then its description and metadata.
pub(super) fn field_info(
    field: &ConfigField,
    table: &[&str],
    state: FieldState<'_>,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let mut lines = vec![
        Line::from(vec![
            Span::styled(key_path(table, field), theme.bold),
            Span::raw(DOCS_BADGE_GAP),
            Span::styled(
                DOCS_BADGE,
                hover_style(theme.keybind_key, state.badge_hovered),
            ),
        ]),
        Line::styled(field.description, theme.item_desc),
        Line::styled(
            format!("{DEFAULT_PREFIX}{}", field.default.format_default()),
            theme.tool_dim,
        ),
    ];
    if !field.choices.is_empty() {
        lines.push(Line::styled(
            format!(
                "{CHOICES_PREFIX}{}",
                field.choices.join(LIST_ITEM_SEPARATOR)
            ),
            theme.tool_dim,
        ));
    }
    if let Some(min) = field.min {
        lines.push(Line::styled(format!("{MIN_PREFIX}{min}"), theme.tool_dim));
    }
    if let Some(max) = field.max {
        lines.push(Line::styled(format!("{MAX_PREFIX}{max}"), theme.tool_dim));
    }
    if let Some(env) = field.env {
        lines.push(Line::styled(format!("{ENV_PREFIX}{env}"), theme.tool_dim));
    }
    lines.push(Line::styled(
        format!("{APPLIES_PREFIX}{}{SENTENCE_END}", state.timing.suffix()),
        theme.tool_dim,
    ));
    lines.push(Line::styled(
        match state.written {
            Some(_) => WRITTEN,
            None => NOT_WRITTEN,
        },
        theme.tool_dim,
    ));
    if state.overridden {
        lines.push(Line::styled(OVERRIDDEN, theme.tool_warning));
    }
    lines
}

/// The widest key name among `fields`, which the value column starts after.
pub(super) fn name_cols<'a>(fields: impl IntoIterator<Item = &'a ConfigField>) -> usize {
    fields
        .into_iter()
        .map(|field| field.name.len())
        .max()
        .unwrap_or_default()
}
