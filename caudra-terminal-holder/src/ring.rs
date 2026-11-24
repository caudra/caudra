use std::collections::VecDeque;

use crate::vt::{Parser, UTF8_CONTINUATIONS};

/// The output a holder keeps for replay, as `caudra serve` keeps it.
pub(crate) const RING_BYTES: usize = 2 * 1024 * 1024;

/// How far past a plain cut eviction looks for a safe place to start.
const CUT_WINDOW: usize = 4 * 1024;

const NEWLINE: u8 = b'\n';

/// The newest terminal output, addressed by its offset since the terminal
/// started. Eviction starts the kept output where a replay can start: after
/// a line outside any escape sequence, else at a character outside one, and
/// inside one only when it runs past [`CUT_WINDOW`].
pub(crate) struct Ring {
    bytes: VecDeque<u8>,
    end: u64,
    capacity: usize,
    /// Where xterm would be, and in which modes, where the kept output starts.
    front: Parser,
}

impl Ring {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            bytes: VecDeque::new(),
            end: 0,
            capacity,
            front: Parser::default(),
        }
    }

    pub(crate) fn start(&self) -> u64 {
        self.end - self.bytes.len() as u64
    }

    pub(crate) fn end(&self) -> u64 {
        self.end
    }

    /// What gives a reset terminal the modes where the kept output starts,
    /// and starts the sequence it starts inside.
    pub(crate) fn restore(&self) -> Vec<u8> {
        let mut restore = Vec::new();
        self.front.restore(&mut restore);
        restore
    }

    pub(crate) fn push(&mut self, output: &[u8]) {
        self.end += output.len() as u64;
        let overflow = (self.bytes.len() + output.len()).saturating_sub(self.capacity);
        let from_ring = overflow.min(self.bytes.len());
        let mut last_evicted = from_ring.checked_sub(1).map(|last| self.bytes[last]);
        let (front, back) = self.bytes.as_slices();
        let from_front = from_ring.min(front.len());
        for evicted in [&front[..from_front], &back[..from_ring - from_front]] {
            self.front.feed(evicted, |_, _, _| {});
        }
        self.bytes.drain(..from_ring);
        let (evicted, kept) = output.split_at(overflow - from_ring);
        self.front.feed(evicted, |_, _, _| {});
        last_evicted = evicted.last().copied().or(last_evicted);
        self.bytes.extend(kept);
        let at_a_line = last_evicted == Some(NEWLINE) && !self.front.in_sequence();
        if overflow > 0 && !at_a_line {
            self.cut();
        }
    }

    /// Drops the kept output up to the first safe place to start within
    /// [`CUT_WINDOW`], if there is one.
    fn cut(&mut self) {
        let mut probe = self.front.clone();
        let mut chosen = None;
        for (index, &byte) in self.bytes.iter().take(CUT_WINDOW).enumerate() {
            if chosen.is_none() && !probe.in_sequence() && !UTF8_CONTINUATIONS.contains(&byte) {
                chosen = Some((index, probe.clone()));
            }
            probe.feed(&[byte], |_, _, _| {});
            if byte == NEWLINE && !probe.in_sequence() {
                chosen = Some((index + 1, probe));
                break;
            }
        }
        if let Some((cut, front)) = chosen {
            self.bytes.drain(..cut);
            self.front = front;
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

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{CUT_WINDOW, Ring};

    const CONTINUATION_BYTE: u8 = 0x80;
    const ALTERNATE_ON: &[u8] = b"\x1b[?1049h";
    const ALTERNATE_OFF: &[u8] = b"\x1b[?1049l";
    const LINE: &[u8] = b"line\n";
    const DCS_STARTED: &[u8] = b"\x1bP";
    const SIXEL_BYTE: u8 = b'q';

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

    #[test_case(b"ab", b"\x1b]0;x\ny\x07zz", b"zz" ; "newline_in_a_string")]
    #[test_case(b"ab", b"\x1b[31mred", b"red" ; "csi")]
    #[test_case(b"\x1b]0;tit", b"le\x07\x1b[1mbold", b"\x1b[1mbold" ; "string_started_before")]
    #[test_case(b"", "\u{e9}t\u{e9}".as_bytes(), b"t\xc3\xa9" ; "split_character")]
    fn eviction_never_starts_inside_a_sequence_or_a_character(
        before: &[u8],
        output: &[u8],
        expected: &[u8],
    ) {
        let capacity = output.len() - 1;
        let mut ring = Ring::new(capacity);
        ring.push(before);

        ring.push(output);

        assert_eq!(kept(&ring, 0).1, expected);
        assert!(ring.restore().is_empty());
    }

    #[test]
    fn eviction_without_a_safe_place_keeps_the_newest_bytes() {
        let capacity = CUT_WINDOW * 2;
        let mut ring = Ring::new(capacity);
        ring.push(&vec![CONTINUATION_BYTE; capacity + 1]);
        assert_eq!(ring.start(), 1);
        assert_eq!(kept(&ring, 0).1.len(), capacity);
    }

    #[test_case(&[ALTERNATE_ON], ALTERNATE_ON ; "set_before_the_start")]
    #[test_case(&[ALTERNATE_ON, ALTERNATE_OFF], b"" ; "set_and_reset_before_the_start")]
    fn the_modes_where_the_kept_output_starts_are_restored(evicted: &[&[u8]], restore: &[u8]) {
        let mut ring = Ring::new(LINE.len() * 2);
        for modes in evicted {
            ring.push(modes);
        }

        for _ in 0..4 {
            ring.push(LINE);
        }

        assert_eq!(ring.restore(), restore);
        assert_eq!(kept(&ring, 0).1, [LINE, LINE].concat());
    }

    #[test]
    fn a_string_longer_than_the_window_is_kept_from_inside_it() {
        let capacity = CUT_WINDOW * 2;
        let mut ring = Ring::new(capacity);
        ring.push(DCS_STARTED);

        ring.push(&vec![SIXEL_BYTE; capacity]);

        assert_eq!(ring.restore(), DCS_STARTED);
        assert_eq!(kept(&ring, 0).1, vec![SIXEL_BYTE; capacity]);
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
