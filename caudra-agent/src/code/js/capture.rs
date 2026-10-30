//! One console stream, kept up to a cap as Workcell's Monty runs keep theirs.

/// Bytes of one stream a run keeps; the rest is counted as cut.
pub(super) const STREAM_CAPTURE_BYTES: usize = 256 * 1024;

#[derive(Debug, Default)]
pub(super) struct Capture {
    pub(super) text: String,
    pub(super) truncated: bool,
}

impl Capture {
    /// Adds `line`, keeping the head on a character boundary once the cap is reached.
    pub(super) fn push_line(&mut self, line: &str) {
        for chunk in [line, "\n"] {
            let room = STREAM_CAPTURE_BYTES.saturating_sub(self.text.len());
            if chunk.len() <= room {
                self.text.push_str(chunk);
                continue;
            }
            self.truncated = true;
            let mut end = room;
            while !chunk.is_char_boundary(end) {
                end -= 1;
            }
            self.text.push_str(&chunk[..end]);
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDE: &str = "é";

    #[test]
    fn a_stream_keeps_its_head_on_a_character_boundary() {
        let mut capture = Capture::default();
        capture.push_line(&"x".repeat(STREAM_CAPTURE_BYTES - 2));
        capture.push_line(WIDE);
        assert!(capture.truncated);
        assert_eq!(capture.text.len(), STREAM_CAPTURE_BYTES - 1);
    }
}
