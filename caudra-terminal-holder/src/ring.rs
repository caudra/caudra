use std::collections::VecDeque;

/// The output a holder keeps for replay, as `caudra serve` keeps it.
pub(crate) const RING_BYTES: usize = 2 * 1024 * 1024;

/// How far past a plain cut eviction looks for a safe place to start.
const CUT_WINDOW: usize = 4 * 1024;

const NEWLINE: u8 = b'\n';
const ESCAPE: u8 = 0x1b;
const CONTINUATION_MASK: u8 = 0b1100_0000;
const CONTINUATION: u8 = 0b1000_0000;

/// The newest terminal output, addressed by its offset since the terminal
/// started. Eviction starts the kept output where a replay can start: never
/// inside an escape sequence or a UTF-8 character when it can help it.
pub(crate) struct Ring {
    bytes: VecDeque<u8>,
    end: u64,
    capacity: usize,
}

impl Ring {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            bytes: VecDeque::new(),
            end: 0,
            capacity,
        }
    }

    pub(crate) fn start(&self) -> u64 {
        self.end - self.bytes.len() as u64
    }

    pub(crate) fn end(&self) -> u64 {
        self.end
    }

    pub(crate) fn push(&mut self, output: &[u8]) {
        self.end += output.len() as u64;
        let output = &output[output.len().saturating_sub(self.capacity)..];
        let overflow = (self.bytes.len() + output.len()).saturating_sub(self.capacity);
        self.bytes.drain(..overflow);
        self.bytes.extend(output);
        if overflow > 0 {
            let window = self.bytes.range(..CUT_WINDOW.min(self.bytes.len()));
            let cut = safe_cut(window.copied());
            self.bytes.drain(..cut);
        }
    }

    /// The kept output from `cursor` on (or from the oldest kept), with the
    /// offset it starts at.
    pub(crate) fn since(&self, cursor: u64) -> (u64, impl Iterator<Item = &[u8]>) {
        let from = cursor.clamp(self.start(), self.end);
        let skip = (from - self.start()) as usize;
        let (front, back) = self.bytes.as_slices();
        let front_skip = skip.min(front.len());
        let back_skip = skip - front_skip;
        let parts = [&front[front_skip..], &back[back_skip..]];
        (from, parts.into_iter().filter(|part| !part.is_empty()))
    }
}

/// Where in `window` kept output should start: after a newline, else at an
/// escape, else at a character boundary, else where the window starts.
fn safe_cut(window: impl Iterator<Item = u8> + Clone) -> usize {
    window
        .clone()
        .position(|byte| byte == NEWLINE)
        .map(|newline| newline + 1)
        .or_else(|| window.clone().position(|byte| byte == ESCAPE))
        .or_else(|| {
            window
                .clone()
                .position(|byte| byte & CONTINUATION_MASK != CONTINUATION)
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{CUT_WINDOW, Ring, safe_cut};

    const CONTINUATION_BYTE: u8 = 0x80;

    #[test_case(b"abc\ndef", 4 ; "after_newline")]
    #[test_case(b"\ndef", 1 ; "after_leading_newline")]
    #[test_case(b"31mred\x1b[0m", 6 ; "at_escape")]
    #[test_case(b"[0m\x1b[1mbold\x1b", 3 ; "at_first_escape")]
    #[test_case(b"\x1b[31mtext\nmore", 10 ; "newline_beats_escape")]
    #[test_case(b"\x82\xaca", 2 ; "after_split_character")]
    #[test_case(b"\x80\x80\x80", 0 ; "no_boundary")]
    #[test_case(b"plain", 0 ; "already_safe")]
    #[test_case(b"", 0 ; "empty")]
    fn safe_cut_picks_a_safe_start(window: &[u8], expected: usize) {
        assert_eq!(safe_cut(window.iter().copied()), expected);
    }

    fn kept(ring: &Ring, cursor: u64) -> (u64, Vec<u8>) {
        let (from, parts) = ring.since(cursor);
        (from, parts.flatten().copied().collect())
    }

    #[test]
    fn eviction_starts_after_a_newline() {
        let mut ring = Ring::new(8);
        ring.push(b"one\ntwo\n");
        ring.push(b"xyz");
        assert_eq!(ring.end(), 11);
        assert_eq!(kept(&ring, 0), (4, b"two\nxyz".to_vec()));
    }

    #[test]
    fn eviction_without_a_safe_place_keeps_the_newest_bytes() {
        let capacity = CUT_WINDOW * 2;
        let mut ring = Ring::new(capacity);
        ring.push(&vec![CONTINUATION_BYTE; capacity + 1]);
        assert_eq!(ring.start(), 1);
        assert_eq!(kept(&ring, 0).1.len(), capacity);
    }

    #[test_case(0, 3, b"defg" ; "before_start_from_start")]
    #[test_case(5, 5, b"fg" ; "inside")]
    #[test_case(99, 7, b"" ; "past_end_from_end")]
    fn since_replays_from_the_cursor(cursor: u64, from: u64, expected: &[u8]) {
        let mut ring = Ring::new(4);
        ring.push(b"abc");
        ring.push(b"defg");
        assert_eq!(kept(&ring, cursor), (from, expected.to_vec()));
    }
}
