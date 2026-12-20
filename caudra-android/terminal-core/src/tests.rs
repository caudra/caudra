use std::sync::Arc;

use test_case::test_case;

use crate::{
    CellSide, ClipboardPolicy, ClipboardTarget, CursorShape, Frame, MouseMode, ScrollAction,
    SelectionKind, TerminalConfig, TerminalEmulator, TerminalError, TerminalEvent, TerminalSize,
    TextRun, Underline, default_theme,
};

const COLUMNS: u16 = 20;
const ROWS: u16 = 5;
const CELL_WIDTH: u16 = 9;
const CELL_HEIGHT: u16 = 18;
const SCROLLBACK: u32 = 100;
const OPAQUE: u32 = 0xff00_0000;

fn size(columns: u16, rows: u16) -> TerminalSize {
    TerminalSize {
        columns,
        rows,
        cell_width_px: CELL_WIDTH,
        cell_height_px: CELL_HEIGHT,
    }
}

fn config(clipboard: ClipboardPolicy) -> TerminalConfig {
    TerminalConfig {
        size: size(COLUMNS, ROWS),
        scrollback_lines: SCROLLBACK,
        theme: default_theme(),
        clipboard,
        kitty_keyboard: true,
    }
}

fn terminal() -> Arc<TerminalEmulator> {
    TerminalEmulator::new(config(ClipboardPolicy::CopyOnly)).expect("valid config")
}

fn row_text(frame: &Frame, row: u16) -> String {
    let mut text = String::new();
    if let Some(line) = frame.lines.iter().find(|line| line.row == row) {
        for run in &line.runs {
            let padding = usize::from(run.column).saturating_sub(text.chars().count());
            text.extend(std::iter::repeat_n(' ', padding));
            text.push_str(&run.text);
        }
    }
    text.trim_end().to_owned()
}

fn first_run(frame: &Frame, row: u16) -> TextRun {
    frame
        .lines
        .iter()
        .find(|line| line.row == row)
        .expect("row rendered")
        .runs[0]
        .clone()
}

fn replies(events: &[TerminalEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            TerminalEvent::Reply { bytes } => Some(String::from_utf8_lossy(bytes).into_owned()),
            _ => None,
        })
        .collect()
}

fn ansi(index: usize) -> u32 {
    default_theme().ansi[index]
}

#[test]
fn empty_screen_renders_no_runs() {
    let frame = terminal().render(false);
    assert!(frame.full);
    assert_eq!(frame.lines.len(), usize::from(ROWS));
    assert!(frame.lines.iter().all(|line| line.runs.is_empty()));
    assert_eq!(frame.background, default_theme().background);
}

#[test_case(b"\x1b[38;2;255;0;128mX", 0xffff_0080 ; "truecolor")]
#[test_case(b"\x1b[38;5;196mX", OPAQUE | 0xff_0000 ; "cube index")]
#[test_case(b"\x1b[38;5;232mX", OPAQUE | 0x08_0808 ; "gray index")]
#[test_case(b"\x1b[31mX", ansi(1) ; "named red")]
#[test_case(b"\x1b[1;31mX", ansi(9) ; "bold is bright")]
#[test_case(b"\x1b[91mX", ansi(9) ; "bright red")]
fn foreground_colors_resolve_to_argb(input: &[u8], expected: u32) {
    let terminal = terminal();
    terminal.feed(input.to_vec());
    assert_eq!(first_run(&terminal.render(false), 0).foreground, expected);
}

#[test]
fn inverse_swaps_and_hidden_matches_background() {
    let terminal = terminal();
    terminal.feed(b"\x1b[7mA\x1b[0;8mB".to_vec());
    let frame = terminal.render(false);
    let runs = &frame.lines[0].runs;
    let theme = default_theme();
    assert_eq!(
        (runs[0].foreground, runs[0].background),
        (theme.background, theme.foreground)
    );
    assert_eq!(runs[1].foreground, runs[1].background);
}

#[test]
fn attributes_map_to_run_fields() {
    let terminal = terminal();
    terminal.feed(b"\x1b[1;3;4:3;9;58;2;1;2;3mX".to_vec());
    let run = first_run(&terminal.render(false), 0);
    assert!(run.bold && run.italic && run.strikeout);
    assert_eq!(run.underline, Underline::Curly);
    assert_eq!(run.underline_color, Some(OPAQUE | 0x01_0203));
}

#[test]
fn runs_split_by_style_and_wide_characters() {
    let terminal = terminal();
    terminal.feed(
        "ab\x1b[31mc\x1b[0m漢\u{fe00}e\u{0301}fg"
            .as_bytes()
            .to_vec(),
    );
    let frame = terminal.render(false);
    let runs: Vec<_> = frame.lines[0]
        .runs
        .iter()
        .map(|run| (run.column, run.columns, run.single_cell, run.text.as_str()))
        .collect();
    assert_eq!(
        runs,
        [
            (0, 2, false, "ab"),
            (2, 1, true, "c"),
            (3, 2, true, "漢\u{fe00}"),
            (5, 1, true, "e\u{0301}"),
            (6, 2, false, "fg")
        ]
    );
}

#[test]
fn split_escape_and_utf8_across_feeds() {
    let terminal = terminal();
    for byte in "\x1b[32mé漢".as_bytes() {
        terminal.feed(vec![*byte]);
    }
    let frame = terminal.render(false);
    assert_eq!(row_text(&frame, 0), "é漢");
    assert_eq!(first_run(&frame, 0).foreground, ansi(2));
}

#[test_case(b"\x1b[6n", "\x1b[1;1R" ; "cursor position")]
#[test_case(b"\x1b[c", "\x1b[?6c" ; "primary device attributes")]
#[test_case(b"\x1b[18t", "\x1b[8;5;20t" ; "size in cells")]
#[test_case(b"\x1b[14t", "\x1b[4;90;180t" ; "size in pixels")]
#[test_case(b"\x1b]11;?\x07", "\x1b]11;rgb:1818/1818/1818\x07" ; "background query")]
#[test_case(b"\x1b]4;1;?\x1b\\", "\x1b]4;1;rgb:acac/4242/4242\x1b\\" ; "palette query")]
#[test_case(b"\x1b[?2004$p", "\x1b[?2004;2$y" ; "private mode report")]
fn queries_answer_with_replies(input: &[u8], expected: &str) {
    assert_eq!(replies(&terminal().feed(input.to_vec())), [expected]);
}

#[test]
fn color_overrides_answer_queries_and_render() {
    let terminal = terminal();
    let events = terminal.feed(b"\x1b]11;rgb:01/02/03\x07\x1b]11;?\x07".to_vec());
    assert_eq!(replies(&events), ["\x1b]11;rgb:0101/0202/0303\x07"]);
    assert_eq!(terminal.render(false).background, OPAQUE | 0x01_0203);
}

#[test]
fn title_bell_and_clipboard_events() {
    let terminal = terminal();
    let events =
        terminal.feed(b"\x1b]2;remote:~\x07\x07\x1b]52;c;aGVsbG8=\x07\x1b]52;c;?\x07".to_vec());
    assert_eq!(
        events,
        [
            TerminalEvent::Title {
                title: Some("remote:~".to_owned())
            },
            TerminalEvent::Bell,
            TerminalEvent::ClipboardStore {
                target: ClipboardTarget::Clipboard,
                text: "hello".to_owned()
            },
        ]
    );
    assert_eq!(terminal.title().as_deref(), Some("remote:~"));
    assert_eq!(terminal.answer_clipboard_load("secret".to_owned()), None);
}

#[test]
fn clipboard_read_waits_for_the_app() {
    let terminal = TerminalEmulator::new(config(ClipboardPolicy::CopyPaste)).expect("valid config");
    let events = terminal.feed(b"\x1b]52;c;?\x07".to_vec());
    assert_eq!(
        events,
        [TerminalEvent::ClipboardLoad {
            target: ClipboardTarget::Clipboard
        }]
    );
    let reply = terminal
        .answer_clipboard_load("hi".to_owned())
        .expect("pending read");
    assert_eq!(reply, b"\x1b]52;c;aGk=\x07");
    assert_eq!(terminal.answer_clipboard_load("hi".to_owned()), None);
}

#[test]
fn synchronized_update_waits_for_its_end_or_flush() {
    let terminal = terminal();
    terminal.feed(b"\x1b[?2026hhidden".to_vec());
    assert_eq!(row_text(&terminal.render(false), 0), "");
    assert!(terminal.sync_pending_millis().is_some());
    terminal.flush_sync();
    assert_eq!(terminal.sync_pending_millis(), None);
    assert_eq!(row_text(&terminal.render(false), 0), "hidden");
}

#[test]
fn render_after_full_reports_only_changed_rows() {
    let terminal = terminal();
    terminal.render(false);
    terminal.feed(b"\x1b[3;1Hx".to_vec());
    let frame = terminal.render(false);
    assert!(!frame.full);
    let rows: Vec<u16> = frame.lines.iter().map(|line| line.row).collect();
    assert!(rows.contains(&2), "{rows:?}");
    assert!(rows.len() <= 2, "{rows:?}");
    assert_eq!(row_text(&frame, 2), "x");
    assert!(terminal.render(true).full);
}

#[test]
fn scrolling_into_history_hides_cursor() {
    let terminal = terminal();
    for line in 0..10 {
        terminal.feed(format!("line{line}\r\n").into_bytes());
    }
    terminal.render(false);
    terminal.scroll(ScrollAction::Lines { delta: 2 });
    let frame = terminal.render(false);
    assert!(frame.full);
    assert_eq!((frame.display_offset, frame.history_lines), (2, 6));
    assert_eq!(row_text(&frame, 0), "line4");
    assert_eq!(frame.cursor.shape, CursorShape::Hidden);
    terminal.scroll(ScrollAction::Bottom);
    let frame = terminal.render(false);
    assert_eq!(
        (frame.display_offset, frame.cursor.row, frame.cursor.shape),
        (0, 4, CursorShape::Block)
    );
}

#[test]
fn alt_screen_restores_shell() {
    let terminal = terminal();
    terminal.feed(b"shell$ \x1b[?1049h\x1b[2;3HTUI".to_vec());
    assert!(terminal.modes().alt_screen);
    assert_eq!(row_text(&terminal.render(false), 1), "  TUI");
    terminal.feed(b"\x1b[?1049l".to_vec());
    let frame = terminal.render(false);
    assert_eq!(row_text(&frame, 0), "shell$");
    assert_eq!((frame.cursor.row, frame.cursor.column), (0, 7));
}

#[test]
fn resize_rewraps_and_redraws() {
    let terminal = terminal();
    terminal.feed(b"abcdefghijKLMNOPQRST".to_vec());
    terminal.render(false);
    terminal.resize(size(10, ROWS)).expect("valid size");
    let frame = terminal.render(false);
    assert!(frame.full);
    assert_eq!((frame.columns, frame.history_lines), (10, 1));
    assert_eq!(row_text(&frame, 0), "KLMNOPQRST");
    terminal.scroll(ScrollAction::Lines { delta: 1 });
    assert_eq!(row_text(&terminal.render(false), 0), "abcdefghij");
    assert_eq!(
        replies(&terminal.feed(b"\x1b[18t".to_vec())),
        ["\x1b[8;5;10t"]
    );
}

#[test_case(0, ROWS ; "no columns")]
#[test_case(COLUMNS, 0 ; "no rows")]
#[test_case(1001, ROWS ; "too wide")]
#[test_case(COLUMNS, 501 ; "too tall")]
fn invalid_sizes_are_refused(columns: u16, rows: u16) {
    assert!(matches!(
        terminal().resize(size(columns, rows)),
        Err(TerminalError::InvalidSize(_))
    ));
    let mut config = config(ClipboardPolicy::Disabled);
    config.size = size(columns, rows);
    assert!(matches!(
        TerminalEmulator::new(config),
        Err(TerminalError::InvalidSize(_))
    ));
}

#[test]
fn invalid_theme_and_scrollback_are_refused() {
    let mut theme = default_theme();
    theme.ansi.pop();
    assert!(matches!(
        terminal().set_theme(theme),
        Err(TerminalError::InvalidTheme(_))
    ));
    let mut config = config(ClipboardPolicy::Disabled);
    config.scrollback_lines = 1_000_000;
    assert!(matches!(
        TerminalEmulator::new(config),
        Err(TerminalError::InvalidScrollback(_))
    ));
}

#[test]
fn theme_change_redraws_with_new_colors() {
    let terminal = terminal();
    terminal.feed(b"\x1b[31mX".to_vec());
    terminal.render(false);
    let mut theme = default_theme();
    theme.ansi[1] = 0xff12_3456;
    terminal.set_theme(theme).expect("valid theme");
    let frame = terminal.render(false);
    assert!(frame.full);
    assert_eq!(first_run(&frame, 0).foreground, 0xff12_3456);
}

#[test]
fn selection_marks_runs_and_copies_text() {
    let terminal = terminal();
    terminal.feed(b"hello world\r\nsecond".to_vec());
    terminal.select_start(0, 6, CellSide::Left, SelectionKind::Simple);
    terminal.select_update(1, 2, CellSide::Right);
    assert_eq!(terminal.selection_text().as_deref(), Some("world\nsec"));
    let frame = terminal.render(false);
    assert!(frame.full);
    let selected: Vec<&str> = frame
        .lines
        .iter()
        .flat_map(|line| &line.runs)
        .filter(|run| run.selected)
        .map(|run| run.text.trim_end())
        .collect();
    assert_eq!(selected[0], "world");
    terminal.select_start(0, 1, CellSide::Left, SelectionKind::Semantic);
    assert_eq!(terminal.selection_text().as_deref(), Some("hello"));
    terminal.clear_selection();
    assert_eq!(terminal.selection_text(), None);
}

#[test]
fn hyperlinks_split_runs() {
    let terminal = terminal();
    terminal.feed(b"a\x1b]8;;https://x.test/\x1b\\link\x1b]8;;\x1b\\b".to_vec());
    let frame = terminal.render(false);
    let runs: Vec<(&str, Option<&str>)> = frame.lines[0]
        .runs
        .iter()
        .map(|run| (run.text.as_str(), run.hyperlink.as_deref()))
        .collect();
    assert_eq!(
        runs,
        [("a", None), ("link", Some("https://x.test/")), ("b", None)]
    );
}

#[test]
fn modes_follow_the_program() {
    let terminal = terminal();
    let modes = terminal.modes();
    assert!(modes.show_cursor && modes.line_wrap && !modes.bracketed_paste);
    assert_eq!(modes.mouse, MouseMode::None);
    terminal.feed(b"\x1b[?2004h\x1b[?1006h\x1b[?1002h\x1b[?1h\x1b[?25l\x1b[>5u".to_vec());
    let modes = terminal.modes();
    assert!(modes.bracketed_paste && modes.sgr_mouse && modes.app_cursor && !modes.show_cursor);
    assert_eq!((modes.mouse, modes.kitty_keyboard), (MouseMode::Drag, 5));
    assert_eq!(terminal.render(false).cursor.shape, CursorShape::Hidden);
}

#[test]
fn cursor_style_and_blinking() {
    let terminal = terminal();
    let events = terminal.feed(b"\x1b[5 q".to_vec());
    assert!(events.contains(&TerminalEvent::CursorBlinkingChanged));
    let cursor = terminal.render(false).cursor;
    assert_eq!((cursor.shape, cursor.blinking), (CursorShape::Beam, true));
}

#[test_case(false, "a\nb\r\nc\x1b", b"a\rb\rc\x1b" ; "plain paste turns line breaks into enter")]
#[test_case(true, "a\x1b[201~\x03b", b"\x1b[200~a[201~b\x1b[201~" ; "bracketed paste strips escapes")]
fn paste_encoding(bracketed: bool, text: &str, expected: &[u8]) {
    let terminal = terminal();
    if bracketed {
        terminal.feed(b"\x1b[?2004h".to_vec());
    }
    assert_eq!(terminal.encode_paste(text.to_owned()), expected);
}

#[test]
fn focus_reports_only_when_requested() {
    let terminal = terminal();
    assert!(terminal.encode_focus(true).is_empty());
    terminal.feed(b"\x1b[?1004h".to_vec());
    assert_eq!(terminal.encode_focus(false), b"\x1b[O");
    assert_eq!(terminal.encode_focus(true), b"\x1b[I");
}

#[test]
fn blank_cells_with_a_background_are_kept() {
    let terminal = terminal();
    terminal.feed(b"\x1b[41m  \x1b[0m  x".to_vec());
    let frame = terminal.render(false);
    let runs: Vec<(u16, u16, u32)> = frame.lines[0]
        .runs
        .iter()
        .map(|run| (run.column, run.columns, run.background))
        .collect();
    assert_eq!(runs, [(0, 2, ansi(1)), (2, 3, default_theme().background)]);
}
