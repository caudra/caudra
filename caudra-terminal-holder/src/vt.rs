//! Follows a terminal's output as xterm parses it: whether a place is
//! inside an escape sequence, and the modes a program set that a reset
//! xterm lacks. A holder cuts the output it keeps outside any sequence and
//! says the modes where it starts, and `caudra serve` marks where a page may
//! start reading.
//!
//! C1 controls written as UTF-8 code points (`C2 9B` for CSI, `C2 9D` for
//! OSC) are not followed: xterm reads them, but programs in UTF-8 terminals
//! write the 7-bit forms.

use std::io::Write;
use std::ops::RangeInclusive;

use memchr::memchr;

const ESC: u8 = 0x1b;
const BEL: u8 = 0x07;
/// CAN and SUB end any sequence.
const CANCELS: [u8; 2] = [0x18, 0x1a];
const C0: RangeInclusive<u8> = 0x00..=0x1f;
const DEL: u8 = 0x7f;
const INTERMEDIATES: RangeInclusive<u8> = 0x20..=0x2f;
const PARAMS: RangeInclusive<u8> = 0x30..=0x3f;
const DIGITS: RangeInclusive<u8> = b'0'..=b'9';
const PRIVATE_MARKERS: RangeInclusive<u8> = 0x3c..=0x3f;
const CSI_FINALS: RangeInclusive<u8> = 0x40..=0x7e;
pub const UTF8_CONTINUATIONS: RangeInclusive<u8> = 0x80..=0xbf;
const CSI_START: u8 = b'[';
const OSC_START: u8 = b']';
/// DCS, APC, PM and SOS, which only ST ends.
const STRING_STARTS: [u8; 4] = *b"P_^X";
const STRING_END: u8 = b'\\';
const KEYPAD_ON: u8 = b'=';
const KEYPAD_OFF: u8 = b'>';
const FULL_RESET: u8 = b'c';
const PRIVATE: u8 = b'?';
const PARAM_SEPARATOR: u8 = b';';
const DECIMAL: u16 = 10;
const SET_MODE: u8 = b'h';
const RESET_MODE: u8 = b'l';
const SOFT_RESET_INTERMEDIATE: u8 = b'!';
const SOFT_RESET: u8 = b'p';
const MAX_PARAMS: usize = 16;
/// The DEC private modes that switch to the alternate screen.
const ALTERNATE_MODES: [u16; 3] = [47, 1047, 1049];
const CURSOR_KEYS: u16 = 1;
const CURSOR_SHOWN: u16 = 25;
pub const SCHEME_REPORT_MODE: u16 = 2031;
/// The other DEC private modes xterm keeps for a page: cursor keys, the
/// cursor shown, mouse reports and their encodings, focus reports,
/// alternate scroll, bracketed paste and colour scheme reports.
const KEPT_MODES: [u16; 12] = [
    CURSOR_KEYS,
    CURSOR_SHOWN,
    1000,
    1002,
    1003,
    1004,
    1005,
    1006,
    1007,
    1015,
    2004,
    SCHEME_REPORT_MODE,
];

/// The modes a program set that a reset xterm lacks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Modes {
    /// A bit for each of [`KEPT_MODES`] that is set.
    kept: u16,
    /// The mode that switched to the alternate screen, while it shows.
    alternate: Option<u16>,
    keypad: bool,
}

impl Default for Modes {
    fn default() -> Self {
        Self {
            kept: bit(CURSOR_SHOWN),
            alternate: None,
            keypad: false,
        }
    }
}

fn bit(mode: u16) -> u16 {
    KEPT_MODES
        .iter()
        .position(|&kept| kept == mode)
        .map_or(0, |index| 1 << index)
}

impl Modes {
    fn private(&mut self, mode: u16, on: bool) {
        if ALTERNATE_MODES.contains(&mode) {
            self.alternate = on.then_some(mode);
        } else if on {
            self.kept |= bit(mode);
        } else {
            self.kept &= !bit(mode);
        }
    }

    /// DECSTR, as xterm.js does it for the modes kept here.
    fn soft_reset(&mut self) {
        self.kept = (self.kept & !bit(CURSOR_KEYS)) | bit(CURSOR_SHOWN);
        self.keypad = false;
    }

    pub fn alternate(&self) -> bool {
        self.alternate.is_some()
    }

    /// The sequences that give a reset xterm these modes, the alternate
    /// screen first.
    pub fn restore(&self, out: &mut Vec<u8>) {
        if let Some(mode) = self.alternate {
            let _ = write!(out, "\x1b[?{mode}h");
        }
        let changed = self.kept ^ Self::default().kept;
        for (index, mode) in KEPT_MODES.iter().enumerate() {
            if changed & (1 << index) != 0 {
                let set = if self.kept & (1 << index) != 0 {
                    SET_MODE
                } else {
                    RESET_MODE
                };
                let _ = write!(out, "\x1b[?{mode}");
                out.push(set);
            }
        }
        if self.keypad {
            out.extend_from_slice(&[ESC, KEYPAD_ON]);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Ground,
    Escape,
    EscapeIntermediate,
    CsiStart,
    /// A CSI that may set a mode, as it starts with `?` or `!`.
    Csi,
    /// Any other CSI.
    CsiSkip,
    /// A string, after the byte that started it.
    String(u8),
    /// An ESC inside a string, which ends it.
    StringEscape(u8),
}

impl State {
    /// What puts a parser in this state.
    fn prefix(self, out: &mut Vec<u8>) {
        match self {
            Self::Ground => {}
            Self::Escape | Self::EscapeIntermediate => out.push(ESC),
            Self::CsiStart | Self::Csi | Self::CsiSkip => out.extend_from_slice(&[ESC, CSI_START]),
            Self::String(start) => out.extend_from_slice(&[ESC, start]),
            Self::StringEscape(start) => out.extend_from_slice(&[ESC, start, ESC]),
        }
    }
}

#[derive(Clone, Default)]
struct Csi {
    marker: Option<u8>,
    intermediate: Option<u8>,
    params: [u16; MAX_PARAMS],
    last: usize,
    started: bool,
    /// Subparameters, too many parameters, or bytes out of order, none of
    /// which a mode is set with.
    unread: bool,
}

impl Csi {
    fn take(&mut self, byte: u8) {
        let first = !self.started;
        self.started = true;
        if self.intermediate.is_some() && PARAMS.contains(&byte) {
            self.unread = true;
        } else if DIGITS.contains(&byte) {
            let param = &mut self.params[self.last];
            *param = param
                .saturating_mul(DECIMAL)
                .saturating_add(u16::from(byte - b'0'));
        } else if byte == PARAM_SEPARATOR && self.last + 1 < MAX_PARAMS {
            self.last += 1;
        } else if first && PRIVATE_MARKERS.contains(&byte) {
            self.marker = Some(byte);
        } else if INTERMEDIATES.contains(&byte) && self.intermediate.is_none() {
            self.intermediate = Some(byte);
        } else {
            self.unread = true;
        }
    }

    fn params(&self) -> &[u16] {
        &self.params[..=self.last]
    }
}

/// Where in the output xterm is and the modes it has, starting outside any
/// sequence with the modes of a reset xterm.
#[derive(Clone)]
pub struct Parser {
    state: State,
    csi: Csi,
    modes: Modes,
}

impl Default for Parser {
    fn default() -> Self {
        Self {
            state: State::Ground,
            csi: Csi::default(),
            modes: Modes::default(),
        }
    }
}

impl Parser {
    pub fn modes(&self) -> Modes {
        self.modes
    }

    pub fn in_sequence(&self) -> bool {
        self.state != State::Ground
    }

    /// What starts the sequence the output is inside, for a reader that
    /// starts here.
    pub fn prefix(&self, out: &mut Vec<u8>) {
        self.state.prefix(out);
    }

    /// What gives a reset xterm the modes here and puts it inside the
    /// sequence the output is in.
    pub fn restore(&self, out: &mut Vec<u8>) {
        self.modes.restore(out);
        self.prefix(out);
    }

    /// Follows `bytes`, telling `text` of each run of them outside any
    /// sequence, as its start and end in `bytes` and the modes there.
    pub fn feed(&mut self, bytes: &[u8], mut text: impl FnMut(usize, usize, Modes)) {
        let mut index = 0;
        while index < bytes.len() {
            if self.state == State::Ground {
                let end = memchr(ESC, &bytes[index..]).map_or(bytes.len(), |at| index + at);
                text(index, end, self.modes);
                if end == bytes.len() {
                    break;
                }
                index = end + 1;
                self.state = State::Escape;
                continue;
            }
            let skipped = match self.state {
                State::String(start) => bytes[index..].iter().position(|byte| {
                    *byte == ESC || CANCELS.contains(byte) || (start == OSC_START && *byte == BEL)
                }),
                State::CsiSkip => bytes[index..]
                    .iter()
                    .position(|byte| !INTERMEDIATES.contains(byte) && !PARAMS.contains(byte)),
                _ => Some(0),
            };
            match skipped {
                Some(at) => index += at,
                None => break,
            }
            self.step(bytes[index]);
            index += 1;
        }
    }

    /// Follows one byte.
    pub fn step(&mut self, byte: u8) {
        self.state = match (self.state, byte) {
            (_, byte) if CANCELS.contains(&byte) => State::Ground,
            (State::String(start), ESC) => State::StringEscape(start),
            (State::String(_), _) | (State::StringEscape(_), STRING_END) => State::Ground,
            (State::StringEscape(_), byte) => {
                self.state = State::Escape;
                return self.step(byte);
            }
            (_, ESC) => State::Escape,
            (state, byte) if C0.contains(&byte) || byte == DEL => state,
            (State::Escape, CSI_START) => State::CsiStart,
            (State::CsiStart, PRIVATE | SOFT_RESET_INTERMEDIATE) => {
                self.csi = Csi::default();
                self.csi.take(byte);
                State::Csi
            }
            (State::CsiStart, byte) => {
                self.state = State::CsiSkip;
                return self.step(byte);
            }
            (State::CsiSkip, byte) if INTERMEDIATES.contains(&byte) || PARAMS.contains(&byte) => {
                State::CsiSkip
            }
            (State::Escape, OSC_START) => State::String(OSC_START),
            (State::Escape, byte) if STRING_STARTS.contains(&byte) => State::String(byte),
            (State::Escape | State::EscapeIntermediate, byte) if INTERMEDIATES.contains(&byte) => {
                State::EscapeIntermediate
            }
            (State::Escape, byte) => {
                self.escape(byte);
                State::Ground
            }
            (State::Csi, byte) if CSI_FINALS.contains(&byte) => {
                self.csi_final(byte);
                State::Ground
            }
            (State::Csi, byte) if byte < DEL => {
                self.csi.take(byte);
                State::Csi
            }
            (State::Ground | State::EscapeIntermediate | State::Csi | State::CsiSkip, _) => {
                State::Ground
            }
        };
    }

    fn escape(&mut self, byte: u8) {
        match byte {
            KEYPAD_ON => self.modes.keypad = true,
            KEYPAD_OFF => self.modes.keypad = false,
            FULL_RESET => self.modes = Modes::default(),
            _ => {}
        }
    }

    fn csi_final(&mut self, byte: u8) {
        let csi = &self.csi;
        if csi.unread {
            return;
        }
        match (csi.marker, csi.intermediate, byte) {
            (Some(PRIVATE), None, SET_MODE | RESET_MODE) => {
                for &mode in csi.params() {
                    self.modes.private(mode, byte == SET_MODE);
                }
            }
            (None, Some(SOFT_RESET_INTERMEDIATE), SOFT_RESET) => self.modes.soft_reset(),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::Parser;

    fn restored(output: &[u8]) -> Vec<u8> {
        let mut parser = Parser::default();
        parser.feed(output, |_, _, _| {});
        let mut restore = Vec::new();
        parser.restore(&mut restore);
        restore
    }

    #[test_case(b"\x1b[?1049h\x1b[?1000;1006h\x1b[?2004h\x1b=", b"\x1b[?1049h\x1b[?1000h\x1b[?1006h\x1b[?2004h\x1b=" ; "set")]
    #[test_case(b"\x1b[?1049h\x1b[?1000h\x1b[?1049l\x1b[?1000l", b"" ; "set_then_reset")]
    #[test_case(b"\x1b[?25l\x1b[?1h\x1b=\x1b[!p", b"" ; "soft_reset")]
    #[test_case(b"\x1b[?1049h\x1b[?2004h\x1bc", b"" ; "full_reset")]
    #[test_case(b"\x1b[?25l", b"\x1b[?25l" ; "hidden_cursor")]
    #[test_case(b"\x1b[?2031;1h", b"\x1b[?1h\x1b[?2031h" ; "scheme_reports_in_mode_list")]
    #[test_case(b"\x1b[?2031h\x1b[?2031l", b"" ; "scheme_reports_disabled")]
    #[test_case(b"\x1b[?2031h\x1bc", b"" ; "scheme_reports_reset")]
    #[test_case(b"\x1b[?1000:1h", b"" ; "subparams")]
    #[test_case(b"\x1b[>1u\x1b[?1004h", b"\x1b[?1004h" ; "kitty_keyboard_ignored")]
    #[test_case(b"\x1b[?1049h\x1bPq#0", b"\x1b[?1049h\x1bP" ; "inside_a_string")]
    #[test_case(b"\x1b]0;title\x1b", b"\x1b]\x1b" ; "esc_in_a_string")]
    #[test_case(b"\x1b[38;2;1;2", b"\x1b[" ; "inside_a_csi")]
    fn restore_gives_a_reset_xterm_the_modes_and_the_sequence(output: &[u8], restore: &[u8]) {
        assert_eq!(restored(output), restore);
    }

    /// What restore gives a reset xterm brings a parser to the same place.
    #[test_case(b"\x1b[?1049h\x1b[?1000;1006h\x1b[?2004h\x1b=" ; "modes")]
    #[test_case(b"\x1b[?47h\x1b]8;;https://" ; "modes_and_a_string")]
    fn restore_round_trips(output: &[u8]) {
        let restore = restored(output);

        assert_eq!(restored(&restore), restore);
    }
}
