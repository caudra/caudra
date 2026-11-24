//! Where a page that lost its place may start reading a terminal's output:
//! never inside an escape sequence, such as the base64 of a picture, which
//! xterm would print as text, and with the modes the output had set by then,
//! which a page that reset its screen lacks.

use std::collections::VecDeque;

use caudra_terminal_holder::vt::{Modes, Parser, UTF8_CONTINUATIONS};

pub(super) use caudra_terminal_holder::vt::SCHEME_REPORT_MODE;

/// Output between two places a page may start at, at most, outside a
/// sequence that runs longer.
pub(super) const CHECKPOINT_BYTES: u64 = 4 * 1024;

#[derive(Clone, Copy, Debug)]
struct Mark {
    at: u64,
    modes: Modes,
}

/// Where a page starts, and what it needs first.
#[derive(Debug, PartialEq)]
pub(super) struct Start {
    pub at: u64,
    /// The modes at `at`, and what starts the sequence `at` is inside, when
    /// the output kept starts nowhere outside one.
    pub restore: Vec<u8>,
    pub alternate: bool,
}

/// Follows a terminal's output as xterm parses it, marking places outside
/// any sequence and the modes there.
pub(super) struct Boundaries {
    parser: Parser,
    marks: Marks,
    fed: u64,
}

/// The places a page may start at, oldest first, and the offset of the
/// newest, as text runs on past it.
struct Marks {
    places: VecDeque<Mark>,
    newest: u64,
}

impl Default for Boundaries {
    fn default() -> Self {
        Self::starting_at(0, &[])
    }
}

impl Boundaries {
    /// Output kept from `offset` on, in the modes and the sequence that
    /// `restore` gives a reset xterm, as a holder says where the output it
    /// keeps starts.
    pub(super) fn starting_at(offset: u64, restore: &[u8]) -> Self {
        let mut parser = Parser::default();
        parser.feed(restore, |_, _, _| {});
        let places = if parser.in_sequence() {
            VecDeque::new()
        } else {
            VecDeque::from([Mark {
                at: offset,
                modes: parser.modes(),
            }])
        };
        Self {
            parser,
            marks: Marks {
                places,
                newest: offset,
            },
            fed: offset,
        }
    }

    pub(super) fn feed(&mut self, bytes: &[u8]) {
        let Self { parser, marks, fed } = self;
        parser.feed(bytes, |index, end, modes| {
            marks.text(*fed, bytes, index, end, modes);
        });
        *fed += bytes.len() as u64;
    }

    /// Forgets places before `start`, where the output kept now starts.
    pub(super) fn forget_before(&mut self, start: u64) {
        let places = &mut self.marks.places;
        let gone = places.partition_point(|mark| mark.at < start);
        places.drain(..gone);
    }

    /// The first place at or after `from` outside any sequence, or the end
    /// of the output when there is none.
    pub(super) fn start(&self, from: u64) -> Start {
        let mut restore = Vec::new();
        let (at, modes) = match self.marks.places.iter().find(|mark| mark.at >= from) {
            Some(mark) => (mark.at, mark.modes),
            None => (self.fed, self.parser.modes()),
        };
        modes.restore(&mut restore);
        if at == self.fed {
            self.parser.prefix(&mut restore);
        }
        Start {
            at,
            restore,
            alternate: modes.alternate(),
        }
    }
}

impl Marks {
    /// Marks text in `modes` from `index` to `end` of `bytes`, which start
    /// at offset `fed`, every [`CHECKPOINT_BYTES`], each at the start of a
    /// character.
    fn text(&mut self, fed: u64, bytes: &[u8], mut index: usize, end: usize, modes: Modes) {
        loop {
            let due = (self.newest + CHECKPOINT_BYTES).saturating_sub(fed);
            index = index.max(usize::try_from(due).unwrap_or(usize::MAX));
            if index >= end {
                return;
            }
            let Some(start) = bytes[index..end]
                .iter()
                .position(|byte| !UTF8_CONTINUATIONS.contains(byte))
            else {
                return;
            };
            index += start;
            self.newest = fed + index as u64;
            self.places.push_back(Mark {
                at: self.newest,
                modes,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{Boundaries, CHECKPOINT_BYTES, UTF8_CONTINUATIONS};

    const PICTURE: &[u8] = b"\x1b]1337;File=inline=1:QUJD";
    const AFTER: &[u8] = b"after";
    const OSC_STARTED: &[u8] = b"\x1b]";
    const KEPT_FROM: u64 = 3 * CHECKPOINT_BYTES + 7;
    const TITLE_ENDED: &[u8] = b"0;title\x07after";
    const ALTERNATE_AND_PASTE: &[u8] = b"\x1b[?1049h\x1b[?2004h";

    fn fed(chunks: &[&[u8]]) -> Boundaries {
        let mut boundaries = Boundaries::default();
        for chunk in chunks {
            boundaries.feed(chunk);
        }
        boundaries
    }

    fn long(len: usize) -> Vec<u8> {
        vec![b'A'; len]
    }

    #[test_case(b"\x07" ; "osc_ended_by_bel")]
    #[test_case(b"\x1b\\" ; "osc_ended_by_st")]
    fn a_page_starts_after_a_picture_longer_than_a_checkpoint(end: &[u8]) {
        let picture = [PICTURE, &long(3 * CHECKPOINT_BYTES as usize), end].concat();
        let mut boundaries = fed(&[&picture, AFTER]);
        boundaries.forget_before(1);

        assert_eq!(boundaries.start(1).at, picture.len() as u64);
    }

    #[test_case(b"\x1bPq#0!40~", b"\x1bP" ; "sixel")]
    #[test_case(b"\x1b[38;2;1;2", b"\x1b[" ; "csi")]
    #[test_case(b"\x1b]0;title\x1bX", b"\x1bX" ; "esc_in_a_string_starts_a_string")]
    #[test_case(b"\x1b]0;title\x1b", b"\x1b]\x1b" ; "esc_in_a_string")]
    fn a_page_that_starts_inside_a_sequence_gets_what_starts_it(unfinished: &[u8], prefix: &[u8]) {
        let boundaries = fed(&[&long(CHECKPOINT_BYTES as usize), unfinished]);

        let start = boundaries.start(CHECKPOINT_BYTES + 1);

        assert_eq!(
            start.at,
            (CHECKPOINT_BYTES as usize + unfinished.len()) as u64
        );
        assert_eq!(start.restore, prefix);
    }

    #[test]
    fn text_is_marked_each_checkpoint_at_the_start_of_a_character() {
        let text = "é".repeat(CHECKPOINT_BYTES as usize);
        let boundaries = fed(&[text.as_bytes()]);

        let at = boundaries.start(1).at;

        assert_eq!(at, CHECKPOINT_BYTES);
        assert!(!UTF8_CONTINUATIONS.contains(&text.as_bytes()[at as usize]));
    }

    #[test]
    fn a_string_longer_than_the_output_kept_starts_the_page_at_the_end_inside_it() {
        let mut boundaries = fed(&[PICTURE, &long(3 * CHECKPOINT_BYTES as usize)]);
        boundaries.forget_before(CHECKPOINT_BYTES);

        let start = boundaries.start(CHECKPOINT_BYTES);

        assert_eq!(
            start.at,
            (PICTURE.len() + 3 * CHECKPOINT_BYTES as usize) as u64
        );
        assert_eq!(start.restore, OSC_STARTED);
    }

    #[test_case(0 ; "at_the_start")]
    #[test_case(CHECKPOINT_BYTES / 2 ; "inside_the_first_checkpoint")]
    #[test_case(CHECKPOINT_BYTES ; "at_the_next_mark")]
    fn output_kept_from_an_offset_marks_from_that_offset(from: u64) {
        let mut boundaries = Boundaries::starting_at(KEPT_FROM, &[]);
        boundaries.feed(&long(2 * CHECKPOINT_BYTES as usize));

        let start = boundaries.start(KEPT_FROM + from);

        let expected = KEPT_FROM + from.next_multiple_of(CHECKPOINT_BYTES);
        assert_eq!(start.at, expected);
        assert!(start.restore.is_empty());
    }

    #[test]
    fn marks_before_the_start_kept_are_forgotten() {
        let mut boundaries = fed(&[&long(4 * CHECKPOINT_BYTES as usize)]);

        boundaries.forget_before(CHECKPOINT_BYTES + 1);

        assert_eq!(
            boundaries.marks.places.front().unwrap().at,
            2 * CHECKPOINT_BYTES
        );
    }

    /// A page that starts where the output a holder kept starts gets the
    /// modes the holder said were set there.
    #[test]
    fn output_kept_from_an_offset_starts_in_the_modes_said() {
        let mut boundaries = Boundaries::starting_at(KEPT_FROM, ALTERNATE_AND_PASTE);
        boundaries.feed(AFTER);

        let start = boundaries.start(KEPT_FROM);

        assert_eq!(start.at, KEPT_FROM);
        assert_eq!(start.restore, ALTERNATE_AND_PASTE);
        assert!(start.alternate);
    }

    /// Output kept from inside a sequence has no place to start at until a
    /// later mark.
    #[test]
    fn output_kept_from_inside_a_sequence_starts_after_it() {
        let mut boundaries = Boundaries::starting_at(KEPT_FROM, OSC_STARTED);
        boundaries.feed(TITLE_ENDED);

        let start = boundaries.start(KEPT_FROM);

        assert_eq!(start.at, KEPT_FROM + TITLE_ENDED.len() as u64);
        assert!(start.restore.is_empty());
    }

    #[test]
    fn a_mark_keeps_the_modes_at_its_place() {
        let mut boundaries = fed(&[
            b"\x1b[?1049h",
            &long(CHECKPOINT_BYTES as usize),
            b"\x1b[?1049l\x1b[?2004h",
        ]);
        boundaries.forget_before(1);

        let start = boundaries.start(1);

        assert!(start.alternate);
        assert_eq!(start.restore, b"\x1b[?1049h");
    }
}
