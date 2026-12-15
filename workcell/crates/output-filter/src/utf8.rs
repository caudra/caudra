/// Appends the decodable prefix of `bytes` to `text` and returns how many bytes it consumed.
///
/// A character the end of `bytes` cuts short stays unconsumed for the caller's next read, while
/// a sequence that can never become valid is replaced now so later valid bytes keep decoding.
pub fn decode_utf8_prefix(bytes: &[u8], text: &mut String) -> usize {
    match std::str::from_utf8(bytes) {
        Ok(decoded) => {
            text.push_str(decoded);
            bytes.len()
        }
        Err(error) if error.error_len().is_none() => {
            let valid = error.valid_up_to();
            text.push_str(&String::from_utf8_lossy(&bytes[..valid]));
            valid
        }
        Err(error) => {
            let end = error.valid_up_to() + error.error_len().unwrap_or(1);
            text.push_str(&String::from_utf8_lossy(&bytes[..end]));
            end
        }
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::decode_utf8_prefix;

    const SMILE: &str = "🙂";
    const PLAIN: &str = "plain";
    const CUT_SMILE: &[u8] = &[b'a', 0xF0, 0x9F];
    const INVALID: &[u8] = &[b'a', 0xFF, b'b'];

    #[test_case(PLAIN.as_bytes(), PLAIN, PLAIN.len() ; "complete_text_is_consumed_whole")]
    #[test_case(CUT_SMILE, "a", 1 ; "a_cut_character_waits_for_more_bytes")]
    #[test_case(INVALID, "a\u{FFFD}", 2 ; "an_invalid_byte_is_replaced_at_once")]
    #[test_case(&[], "", 0 ; "nothing_decodes_nothing")]
    fn decodes_the_available_prefix(bytes: &[u8], expected: &str, consumed: usize) {
        let mut text = String::new();
        assert_eq!(decode_utf8_prefix(bytes, &mut text), consumed);
        assert_eq!(text, expected);
    }

    #[test]
    fn a_character_split_across_reads_decodes_once_complete() {
        let bytes = SMILE.as_bytes();
        let mut text = String::new();
        let mut pending = bytes[..2].to_vec();
        let consumed = decode_utf8_prefix(&pending, &mut text);
        pending.drain(..consumed);
        pending.extend_from_slice(&bytes[2..]);
        let consumed = decode_utf8_prefix(&pending, &mut text);
        assert_eq!(consumed, pending.len());
        assert_eq!(text, SMILE);
    }
}
