//! What a failed response may tell a person: the server's own message,
//! bounded and on one line, with every secret the request carried taken out
//! before anything is cut.

use futures_lite::AsyncReadExt;
use serde_json::Value;

use crate::client::Response;

/// How many characters of a server's message an error repeats.
pub const DETAIL_CAP: usize = 400;
/// How much of a failed response's body is read for its message.
pub const MAX_ERROR_BYTES: u64 = 64 * 1024;
const REDACTED: &str = "[redacted]";
const ELLIPSIS: char = '…';
const HTML_PREFIXES: [&str; 2] = ["<!doctype", "<html"];
const HTML_SNIFF_CHARS: usize = 16;

/// The body of a failed `response`, up to [`MAX_ERROR_BYTES`]. A longer one,
/// or one that does not arrive, gives none: the status still says what
/// happened.
pub async fn error_body(response: Response) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    response
        .into_body()
        .take(MAX_ERROR_BYTES + 1)
        .read_to_end(&mut bytes)
        .await
        .ok()?;
    (bytes.len() as u64 <= MAX_ERROR_BYTES).then_some(bytes)
}

/// The message `body` carries: a JSON body's `error.message`, else its
/// string `error`, `message` or `detail`, else a plain-text body, never
/// markup. Control characters become spaces, every one of `secrets` is
/// redacted, and only then is the text cut to [`DETAIL_CAP`].
pub fn error_detail(body: &[u8], secrets: &[&str]) -> Option<String> {
    let text = String::from_utf8_lossy(body);
    let text = text.trim();
    if text.is_empty() || is_html(text) {
        return None;
    }
    let message = match serde_json::from_str::<Value>(text) {
        Ok(value) => json_message(&value)?,
        Err(_) => text.to_owned(),
    };
    safe_detail(&message, secrets)
}

/// `text` as an error may repeat it: on one line, every one of `secrets`
/// redacted, and only then cut to [`DETAIL_CAP`]. `None` when nothing is
/// left.
pub fn safe_detail(text: &str, secrets: &[&str]) -> Option<String> {
    let message = redacted(&one_line(&redacted(text, secrets)), secrets);
    (!message.is_empty()).then(|| truncated(&message))
}

fn json_message(value: &Value) -> Option<String> {
    let value = value
        .as_array()
        .and_then(|items| items.first())
        .unwrap_or(value);
    let error = value.get("error");
    [
        error.and_then(|error| error.get("message")),
        error,
        value.get("message"),
        value.get("detail"),
    ]
    .into_iter()
    .flatten()
    .find_map(Value::as_str)
    .map(str::to_owned)
}

fn redacted(text: &str, secrets: &[&str]) -> String {
    secrets
        .iter()
        .filter(|secret| !secret.is_empty())
        .fold(text.to_owned(), |text, secret| {
            text.replace(secret, REDACTED)
        })
}

fn one_line(text: &str) -> String {
    text.split(|character: char| character.is_control() || character.is_whitespace())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn truncated(text: &str) -> String {
    if text.chars().count() <= DETAIL_CAP {
        return text.to_owned();
    }
    let kept: String = text.chars().take(DETAIL_CAP).collect();
    format!("{}{ELLIPSIS}", kept.trim_end())
}

fn is_html(text: &str) -> bool {
    let head = text
        .chars()
        .take(HTML_SNIFF_CHARS)
        .collect::<String>()
        .to_ascii_lowercase();
    HTML_PREFIXES.iter().any(|prefix| head.starts_with(prefix))
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const KEY: &str = "sk-detail-canary-5e21";

    #[test_case(r#"{"error": {"message": "bad model", "param": "sk-detail-canary-5e21"}}"#, "bad model" ; "only_the_message_of_a_json_body")]
    #[test_case(r#"{"error": "no such model"}"#, "no such model" ; "a_string_error")]
    #[test_case(r#"[{"detail": "busy"}]"#, "busy" ; "the_first_of_a_list")]
    #[test_case("plain\n\ttext\u{7}here", "plain text here" ; "control_characters_become_spaces")]
    fn a_detail_keeps_only_the_message(body: &str, expected: &str) {
        assert_eq!(
            error_detail(body.as_bytes(), &[KEY]).as_deref(),
            Some(expected)
        );
    }

    #[test_case(r#"{"error": {"message": "bad key sk-detail-canary-5e21"}}"# ; "in_a_json_message")]
    #[test_case("refused sk-detail-canary-5e21" ; "in_plain_text")]
    fn an_echoed_key_is_redacted(body: &str) {
        let detail = error_detail(body.as_bytes(), &[KEY]).unwrap();
        assert!(!detail.contains(KEY), "{detail}");
        assert!(detail.contains(REDACTED), "{detail}");
    }

    #[test]
    fn a_key_past_the_cap_is_redacted_before_the_cut() {
        let filler = "x".repeat(DETAIL_CAP - KEY.len() / 2);
        let body = format!("{filler} {KEY}");

        let detail = error_detail(body.as_bytes(), &[KEY]).unwrap();

        let half = &KEY[..KEY.len() / 2];
        assert!(!detail.contains(half), "{detail}");
        assert!(detail.ends_with(ELLIPSIS));
        assert_eq!(detail.chars().count(), DETAIL_CAP + 1);
    }

    #[test_case("<!DOCTYPE html><p>gateway</p>" ; "markup")]
    #[test_case(r#"{"code": 7}"# ; "json_without_a_message")]
    #[test_case("  " ; "blank")]
    fn a_body_without_a_message_gives_none(body: &str) {
        assert_eq!(error_detail(body.as_bytes(), &[KEY]), None);
    }
}
