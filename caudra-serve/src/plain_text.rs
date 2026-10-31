//! Names that come from the disk, from sessions, or from other processes,
//! made safe to show in a message: a newline shown as `\n`, so the message
//! stays one line, and every other control character a terminal would act on
//! dropped, bidi controls included.

const NEWLINE: char = '\n';
const ESCAPED_NEWLINE: &str = "\\n";

pub(crate) fn plain(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    for character in text.chars() {
        if character == NEWLINE {
            plain.push_str(ESCAPED_NEWLINE);
        } else if !character.is_control() && !is_bidi_control(character) {
            plain.push(character);
        }
    }
    plain
}

/// The marks, embeddings, overrides, and isolates that reorder the text
/// around them, so a name could make the message read otherwise.
fn is_bidi_control(character: char) -> bool {
    matches!(
        character,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::plain;

    #[test_case("notes ü.txt", "notes ü.txt" ; "kept")]
    #[test_case("two\nlines", "two\\nlines" ; "newline_escaped")]
    #[test_case("evil\u{1b}[2J\u{7}\r\t", "evil[2J" ; "controls_dropped")]
    #[test_case("a\u{202E}b\u{2066}c", "abc" ; "bidi_dropped")]
    fn a_name_shows_on_one_line_without_controls(text: &str, expected: &str) {
        assert_eq!(plain(text), expected);
    }
}
