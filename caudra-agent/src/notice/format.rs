//! Small formatters notice text shares with the terminal UI.

const MINUTE_SECONDS: u64 = 60;
const HOUR_SECONDS: u64 = 3_600;

/// `2m14s`, `1h03m`, `41s`: a span of seconds as a run card reads it.
pub fn format_elapsed(seconds: u64) -> String {
    if seconds >= HOUR_SECONDS {
        format!(
            "{}h{:02}m",
            seconds / HOUR_SECONDS,
            seconds % HOUR_SECONDS / MINUTE_SECONDS
        )
    } else if seconds >= MINUTE_SECONDS {
        format!(
            "{}m{:02}s",
            seconds / MINUTE_SECONDS,
            seconds % MINUTE_SECONDS
        )
    } else {
        format!("{seconds}s")
    }
}

/// `text` as one markdown code span drawn as written, on one line.
pub fn markdown_code_span(text: &str) -> String {
    if text.contains(['\n', '\r']) {
        let mut single_line = String::with_capacity(text.len());
        for character in text.chars() {
            if matches!(character, '\n' | '\r') {
                if !single_line.ends_with(' ') {
                    single_line.push(' ');
                }
            } else {
                single_line.push(character);
            }
        }
        return markdown_code_span(&single_line);
    }
    if text.is_empty()
        || text.starts_with('`')
        || text.starts_with(' ')
        || text.ends_with('`')
        || text.ends_with(' ')
    {
        return format!("<code>{}</code>", html_text(text));
    }
    let longest_run = text
        .split(|character| character != '`')
        .map(str::len)
        .max()
        .unwrap_or(0);
    let delimiter = "`".repeat(longest_run.saturating_add(1).max(1));
    format!("{delimiter}{text}{delimiter}")
}

fn html_text(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
