//! A tool call whose arguments are the whole result, laid out as they arrive.
//!
//! Providers stream arguments as compact JSON, often one line long, and a
//! result is only legible with its structure drawn. Reformatting resumes from
//! fragment to fragment, so the text a card draws while the call streams is
//! the text `serde_json::to_string_pretty` would print for the finished value,
//! and the swap to the settled card moves nothing.

const INDENT: &str = "  ";

#[derive(Default)]
pub(super) struct PrettyJson {
    depth: usize,
    quoted: bool,
    escaped: bool,
    /// A container just opened. Its newline waits for the next character,
    /// because an empty container stays on one line.
    opened: bool,
}

impl PrettyJson {
    /// Hands `emit` the laid-out text `c` adds, which may be nothing.
    pub(super) fn push(&mut self, c: char, mut emit: impl FnMut(char)) {
        if self.quoted {
            emit(c);
            match (self.escaped, c) {
                (true, _) => self.escaped = false,
                (false, '\\') => self.escaped = true,
                (false, '"') => self.quoted = false,
                _ => {}
            }
            return;
        }
        if c.is_whitespace() {
            return;
        }
        if std::mem::take(&mut self.opened) {
            if matches!(c, '}' | ']') {
                self.depth = self.depth.saturating_sub(1);
                emit(c);
                return;
            }
            self.newline(&mut emit);
        }
        match c {
            '{' | '[' => {
                emit(c);
                self.depth += 1;
                self.opened = true;
            }
            '}' | ']' => {
                self.depth = self.depth.saturating_sub(1);
                self.newline(&mut emit);
                emit(c);
            }
            ',' => {
                emit(c);
                self.newline(&mut emit);
            }
            ':' => {
                emit(c);
                emit(' ');
            }
            '"' => {
                emit(c);
                self.quoted = true;
            }
            _ => emit(c),
        }
    }

    fn newline(&self, emit: &mut impl FnMut(char)) {
        emit('\n');
        for _ in 0..self.depth {
            INDENT.chars().for_each(&mut *emit);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PrettyJson;
    use serde_json::{Value, json};
    use test_case::test_case;

    fn laid_out(fragments: &[&str]) -> String {
        let mut pretty = PrettyJson::default();
        let mut out = String::new();
        for fragment in fragments {
            for c in fragment.chars() {
                pretty.push(c, |c| out.push(c));
            }
        }
        out
    }

    #[test_case(json!({"answer": "yes"}) ; "flat")]
    #[test_case(json!({"a": {"b": [1, 2.5, -3e7]}, "c": [true, false, null]}) ; "nested")]
    #[test_case(json!({"empty": {}, "none": [], "deep": [{}, []]}) ; "empty_containers")]
    #[test_case(json!({"text": "say \"hi\"\n\\ {not: [structure]}, ok"}) ; "escapes_and_punctuation_in_strings")]
    #[test_case(json!({"text": "é 漢字 🦀 \u{1}"}) ; "unicode")]
    #[test_case(json!([{"k": "v"}, 1]) ; "array_root")]
    fn every_split_lays_out_like_serde(value: Value) {
        let compact = serde_json::to_string(&value).unwrap();
        let expected = serde_json::to_string_pretty(&value).unwrap();
        let boundaries: Vec<usize> = compact.char_indices().map(|(i, _)| i).collect();
        for split in boundaries {
            let (head, tail) = compact.split_at(split);
            assert_eq!(laid_out(&[head, tail]), expected, "split at {split}");
        }
    }

    #[test]
    fn whitespace_between_tokens_is_dropped() {
        let spaced = "{ \"a\" :\n [ 1 ,\t2 ] }";
        let expected = serde_json::to_string_pretty(&json!({"a": [1, 2]})).unwrap();
        assert_eq!(laid_out(&[spaced]), expected);
    }

    #[test]
    fn a_partial_document_is_laid_out_so_far() {
        assert_eq!(laid_out(&[r#"{"a":[1,"#]), "{\n  \"a\": [\n    1,\n    ");
    }
}
