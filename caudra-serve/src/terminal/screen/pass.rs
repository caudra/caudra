//! What a shell writes that the emulator does not draw but a page acts on:
//! titles, notifications, the clipboard, prompt marks, colours, bells,
//! queries xterm answers, and images, iTerm2 inline images and sixel, which
//! xterm draws over cells and only text written there erases. An
//! allowlist, since any other sequence that changes how xterm draws would
//! break the screen the frames keep in step.

use std::collections::VecDeque;
use std::io::Write;
use std::ops::RangeInclusive;
use std::time::Instant;

use alacritty_terminal::vte::{Params, Perform};

use crate::terminal::RING_BYTES;
use crate::terminal::boundary::SCHEME_REPORT_MODE;

pub(super) const BEL: u8 = 0x07;
const OSC_START: &[u8] = b"\x1b]";
const CSI_START: &[u8] = b"\x1b[";
const DCS_START: &[u8] = b"\x1bP";
const STRING_END: &[u8] = b"\x1b\\";
const PARAM_SEPARATOR: u8 = b';';
/// What the parser reads for a parameter the shell left out.
const DEFAULT_PARAM: u16 = 0;
const SUBPARAM_SEPARATOR: u8 = b':';
/// The bytes of pass-through but images a terminal keeps for its sync
/// sockets.
const PENDING_BYTES: usize = 64 * 1024;
/// The bytes of images a terminal keeps for its sync sockets apart from
/// [`PENDING_BYTES`]: as much as the output a raw socket replays.
const PENDING_IMAGE_BYTES: usize = RING_BYTES;
/// The longest image sequence passed, as long as the images kept may be.
/// vte holds a whole OSC however long until it ends, so this bounds only
/// what is kept of one; a device control string is held only up to here.
const IMAGE_BYTES: usize = PENDING_IMAGE_BYTES;
const TITLE_OSCS: [&[u8]; 2] = [b"0", b"2"];
const CWD_OSC: &[u8] = b"7";
const NOTIFY_OSC: &[u8] = b"9";
const PROGRESS_PARAM: &[u8] = b"4";
const NOTIFY_OSCS: [&[u8]; 2] = [b"777", b"99"];
const CLIPBOARD_OSC: &[u8] = b"52";
const PROMPT_OSC: &[u8] = b"133";
const PROMPT_START_PARAM: &[u8] = b"A";
const COLOUR_OSCS: [&[u8]; 11] = [
    b"4", b"5", b"10", b"11", b"12", b"17", b"19", b"104", b"110", b"111", b"112",
];
const QUERY_PARAM: &[u8] = b"?";
const PRIVATE_MARKERS: RangeInclusive<u8> = 0x3c..=0x3f;
const DA_ACTION: char = 'c';
const DSR_ACTION: char = 'n';
const CURSOR_REPORT: u16 = 6;
const XTVERSION_ACTION: char = 'q';
const DECRQM_ACTION: char = 'p';
const DECRQM_INTERMEDIATE: u8 = b'$';
const KITTY_ACTION: char = 'u';
const WINDOW_ACTION: char = 't';
/// `CSI 14 t`, `16 t`, `18 t` and `19 t` ask for sizes in pixels and cells.
const SIZE_QUERIES: [u16; 4] = [14, 16, 18, 19];
const SET_MODE: char = 'h';
const RESET_MODE: char = 'l';
const SYNC_UPDATE_MODE: u16 = 2026;
pub(super) const SCHEME_REPORTS_ON: &[u8] = b"\x1b[?2031h";
pub(super) const SCHEME_REPORTS_OFF: &[u8] = b"\x1b[?2031l";
/// The DEC private modes that switch between the primary and the alternate
/// screen.
const ALTERNATE_MODES: [u16; 3] = [47, 1047, 1049];
/// SU, DL and ED: each scrolls up to a screen of rows into the history, or
/// clears it.
const SCROLLING_ACTIONS: [char; 3] = ['S', 'M', 'J'];
/// RIS, which clears the history.
const RESET_ACTION: u8 = b'c';
const DCS_QUERY_ACTION: char = 'q';
/// DECRQSS (`$q`) and XTGETTCAP (`+q`).
const DCS_QUERY_INTERMEDIATES: [u8; 2] = *b"$+";
/// A device control string ending in `q` with no intermediates is sixel.
const SIXEL_ACTION: char = 'q';
const IMAGE_OSC: &[u8] = b"1337";
/// The one OSC 1337 command passed, an iTerm2 inline image.
const IMAGE_FILE_PREFIX: &[u8] = b"File=";
const PRIVATE: u8 = b'?';
const SECONDARY: u8 = b'>';
const TERTIARY: u8 = b'=';
const POP: u8 = b'<';

/// What a pass-through item does, which says whether a later one replaces it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Title,
    Cwd,
    Progress,
    /// A prompt mark the page marks the cursor's line for: `A`, which
    /// starts a prompt.
    PromptStart,
    /// Any other prompt mark, which only says what the shell does.
    Prompt,
    Bell,
    Query,
    /// An image xterm draws from the cursor's cell. A page that gets the
    /// whole screen, new or after a restart, gets back no image it had:
    /// their cells stay blank until the program draws them again.
    Image,
    Other,
}

/// The kinds whose last item says all a late page needs.
const STATES: [Kind; 3] = [Kind::Title, Kind::Cwd, Kind::Progress];
/// The kinds a later item replaces.
const COALESCING: [Kind; 4] = [Kind::Title, Kind::Cwd, Kind::Progress, Kind::Bell];

/// Where the page needs the cursor for an item: at the start of the line a
/// prompt started on, which the page marks, or where an image was drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Place {
    pub row: usize,
    pub column: usize,
    /// [`super::Screen::scrolled`] at the item.
    pub scrolled: u64,
    pub alternate: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Item {
    pub kind: Kind,
    pub bytes: Vec<u8>,
    /// Where a prompt starts or an image goes.
    pub place: Option<Place>,
}

impl Item {
    fn new(kind: Kind, bytes: Vec<u8>) -> Self {
        Self {
            kind,
            bytes,
            place: None,
        }
    }
}

/// A terminal's pass-through in the order the shell wrote it, numbered so
/// each sync socket takes what came after what it took, and the last item
/// of each state kind for sockets that join later.
#[derive(Default)]
pub(super) struct Pending {
    items: VecDeque<(u64, Item)>,
    next: u64,
    /// The bytes of the items but images, at most [`PENDING_BYTES`].
    bytes: usize,
    /// The bytes of the images, at most [`PENDING_IMAGE_BYTES`].
    image_bytes: usize,
    latest: [Option<Vec<u8>>; STATES.len()],
    /// The number of the item of each coalescing kind, if still kept.
    coalescing: [Option<u64>; COALESCING.len()],
}

impl Pending {
    pub(super) fn push(&mut self, item: Item) {
        if let Some(state) = STATES.iter().position(|&kind| kind == item.kind) {
            self.latest[state] = Some(item.bytes.clone());
        }
        if let Some(kind) = COALESCING.iter().position(|&kind| kind == item.kind)
            && let Some(number) = self.coalescing[kind].replace(self.next)
            && let Ok(index) = self.items.binary_search_by_key(&number, |&(kept, _)| kept)
            && let Some((_, replaced)) = self.items.remove(index)
        {
            self.bytes -= replaced.bytes.len();
        }
        let image = item.kind == Kind::Image;
        *self.held(image) += item.bytes.len();
        self.items.push_back((self.next, item));
        self.next += 1;
        let dropped = self.trim(image);
        if dropped > 0 {
            tracing::debug!(
                dropped,
                image,
                kept = self.items.len(),
                bytes = self.bytes,
                image_bytes = self.image_bytes,
                "dropped pass-through no sync socket took"
            );
        }
    }

    fn held(&mut self, images: bool) -> &mut usize {
        if images {
            &mut self.image_bytes
        } else {
            &mut self.bytes
        }
    }

    /// Drops the oldest images, or the oldest other items, queries last,
    /// until they fit their budget, and counts those dropped.
    fn trim(&mut self, images: bool) -> usize {
        let budget = if images {
            PENDING_IMAGE_BYTES
        } else {
            PENDING_BYTES
        };
        let mut dropped = 0;
        while *self.held(images) > budget {
            let ours = |item: &Item| (item.kind == Kind::Image) == images;
            let index = self
                .items
                .iter()
                .position(|(_, kept)| ours(kept) && kept.kind != Kind::Query)
                .or_else(|| self.items.iter().position(|(_, kept)| ours(kept)));
            let Some((_, gone)) = index.and_then(|index| self.items.remove(index)) else {
                break;
            };
            *self.held(images) -= gone.bytes.len();
            dropped += 1;
        }
        dropped
    }

    /// The number the next item gets.
    pub(super) fn end(&self) -> u64 {
        self.next
    }

    /// The items numbered `from` on.
    pub(super) fn since(&self, from: u64) -> impl Iterator<Item = &Item> {
        let start = self.items.partition_point(|&(number, _)| number < from);
        self.items.range(start..).map(|(_, item)| item)
    }

    /// The last title, cwd and progress.
    pub(super) fn states(&self) -> impl Iterator<Item = &[u8]> {
        self.latest.iter().flatten().map(Vec::as_slice)
    }
}

/// A side parser's view of the shell's output: the pass-through item that
/// its last byte ended, whether that byte ended a sequence after which the
/// emulator counts the rows it scrolled, and whether a synchronized update
/// is open.
#[derive(Default)]
pub(super) struct Scan {
    pub found: Option<Item>,
    /// The last byte ended a sequence that may scroll a screen of rows into
    /// the history, clear it, or switch screens.
    pub recount: bool,
    /// The device control string passed so far: a query until it outgrows
    /// [`PENDING_BYTES`], or sixel until it outgrows [`IMAGE_BYTES`].
    dcs: Option<Item>,
    /// When the shell opened a synchronized update it has not closed.
    pub updating: Option<Instant>,
    scheme_reports: bool,
    /// [`Self::found`] asks where the cursor is, so the page needs the
    /// cursor where it was at the query.
    pub at_cursor: bool,
}

impl Scan {
    pub(super) fn recovered(&self) -> Self {
        Self {
            scheme_reports: self.scheme_reports,
            ..Self::default()
        }
    }

    pub(super) fn scheme_mode(&self) -> &'static [u8] {
        if self.scheme_reports {
            SCHEME_REPORTS_ON
        } else {
            SCHEME_REPORTS_OFF
        }
    }

    fn set_scheme_reports(&mut self, enabled: bool) {
        self.scheme_reports = enabled;
        self.found = Some(Item::new(Kind::Other, self.scheme_mode().to_vec()));
    }
}

fn first(params: &Params) -> Option<u16> {
    params
        .iter()
        .next()
        .and_then(|param| param.first().copied())
}

/// Writes `params` as the shell wrote them, but for a lone default.
fn write_params(out: &mut Vec<u8>, params: &Params) {
    if params.len() == 1 && first(params) == Some(DEFAULT_PARAM) {
        return;
    }
    for (index, param) in params.iter().enumerate() {
        if index > 0 {
            out.push(PARAM_SEPARATOR);
        }
        for (sub, value) in param.iter().enumerate() {
            if sub > 0 {
                out.push(SUBPARAM_SEPARATOR);
            }
            let _ = write!(out, "{value}");
        }
    }
}

/// `start`, the private markers, the parameters, the other intermediates
/// and the final byte, as ECMA-48 orders them.
fn control(start: &[u8], params: &Params, intermediates: &[u8], action: char) -> Vec<u8> {
    let mut bytes = start.to_vec();
    bytes.extend(
        intermediates
            .iter()
            .filter(|byte| PRIVATE_MARKERS.contains(byte)),
    );
    write_params(&mut bytes, params);
    bytes.extend(
        intermediates
            .iter()
            .filter(|byte| !PRIVATE_MARKERS.contains(byte)),
    );
    let _ = write!(bytes, "{action}");
    bytes
}

fn csi_kind(params: &Params, intermediates: &[u8], action: char) -> Option<Kind> {
    match (action, intermediates) {
        (DA_ACTION, [] | [SECONDARY] | [TERTIARY])
        | (DSR_ACTION, [] | [PRIVATE])
        | (XTVERSION_ACTION, [SECONDARY])
        | (KITTY_ACTION, [PRIVATE]) => Some(Kind::Query),
        (DECRQM_ACTION, _) if intermediates.contains(&DECRQM_INTERMEDIATE) => Some(Kind::Query),
        (WINDOW_ACTION, []) if first(params).is_some_and(|op| SIZE_QUERIES.contains(&op)) => {
            Some(Kind::Query)
        }
        (KITTY_ACTION, [SECONDARY | POP | TERTIARY]) => Some(Kind::Other),
        _ => None,
    }
}

fn osc_kind(params: &[&[u8]]) -> Option<Kind> {
    let (&number, rest) = params.split_first()?;
    let kind = if TITLE_OSCS.contains(&number) {
        Kind::Title
    } else if number == CWD_OSC {
        Kind::Cwd
    } else if number == NOTIFY_OSC {
        if rest.first() == Some(&PROGRESS_PARAM) {
            Kind::Progress
        } else {
            Kind::Other
        }
    } else if number == PROMPT_OSC {
        if rest.first() == Some(&PROMPT_START_PARAM) {
            Kind::PromptStart
        } else {
            Kind::Prompt
        }
    } else if number == IMAGE_OSC {
        if rest
            .first()
            .is_some_and(|command| command.starts_with(IMAGE_FILE_PREFIX))
        {
            Kind::Image
        } else {
            return None;
        }
    } else if NOTIFY_OSCS.contains(&number) || number == CLIPBOARD_OSC {
        Kind::Other
    } else if COLOUR_OSCS.contains(&number) {
        if rest.contains(&QUERY_PARAM) {
            Kind::Query
        } else {
            Kind::Other
        }
    } else {
        return None;
    };
    Some(kind)
}

impl Perform for Scan {
    fn execute(&mut self, byte: u8) {
        if byte == BEL {
            self.found = Some(Item::new(Kind::Bell, vec![BEL]));
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], bell_terminated: bool) {
        let Some(kind) = osc_kind(params) else {
            return;
        };
        let mut bytes = OSC_START.to_vec();
        for (index, param) in params.iter().enumerate() {
            if index > 0 {
                bytes.push(PARAM_SEPARATOR);
            }
            bytes.extend_from_slice(param);
        }
        if bell_terminated {
            bytes.push(BEL);
        } else {
            bytes.extend_from_slice(STRING_END);
        }
        if kind == Kind::Image && bytes.len() > IMAGE_BYTES {
            tracing::debug!(
                bytes = bytes.len(),
                "dropped an inline image too large to pass"
            );
            return;
        }
        self.found = Some(Item::new(kind, bytes));
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: char) {
        if ignore {
            return;
        }
        if intermediates == [PRIVATE] && matches!(action, SET_MODE | RESET_MODE) {
            let sets = |modes: &[u16]| {
                params
                    .iter()
                    .any(|param| param.first().is_some_and(|mode| modes.contains(mode)))
            };
            if sets(&[SYNC_UPDATE_MODE]) {
                self.updating = match action {
                    SET_MODE => self.updating.or_else(|| Some(Instant::now())),
                    _ => None,
                };
            }
            self.recount |= sets(&ALTERNATE_MODES);
            if params.iter().any(|param| param == [SCHEME_REPORT_MODE]) {
                self.set_scheme_reports(action == SET_MODE);
            }
            return;
        }
        if SCROLLING_ACTIONS.contains(&action) {
            self.recount = true;
            return;
        }
        if let Some(kind) = csi_kind(params, intermediates, action) {
            self.at_cursor = action == DSR_ACTION && first(params) == Some(CURSOR_REPORT);
            self.found = Some(Item::new(
                kind,
                control(CSI_START, params, intermediates, action),
            ));
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], ignore: bool, byte: u8) {
        if !ignore && intermediates.is_empty() && byte == RESET_ACTION {
            self.recount = true;
            if self.scheme_reports {
                self.set_scheme_reports(false);
            }
        }
    }

    /// Keeps only queries and sixel: any other device control string would
    /// draw what neither the emulator nor the page's image support does.
    fn hook(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: char) {
        if ignore {
            return;
        }
        let kind = if action == DCS_QUERY_ACTION
            && intermediates
                .iter()
                .any(|byte| DCS_QUERY_INTERMEDIATES.contains(byte))
        {
            Kind::Query
        } else if action == SIXEL_ACTION && intermediates.is_empty() {
            Kind::Image
        } else {
            return;
        };
        self.dcs = Some(Item::new(
            kind,
            control(DCS_START, params, intermediates, action),
        ));
    }

    fn put(&mut self, byte: u8) {
        let Some(dcs) = &mut self.dcs else {
            return;
        };
        let limit = if dcs.kind == Kind::Image {
            IMAGE_BYTES
        } else {
            PENDING_BYTES
        };
        if dcs.bytes.len() + STRING_END.len() < limit {
            dcs.bytes.push(byte);
        } else {
            tracing::debug!(
                kind = ?dcs.kind,
                limit,
                "dropped a device control string too large to pass"
            );
            self.dcs = None;
        }
    }

    fn unhook(&mut self) {
        if let Some(mut dcs) = self.dcs.take() {
            dcs.bytes.extend_from_slice(STRING_END);
            self.found = Some(dcs);
        }
    }

    fn terminated(&self) -> bool {
        self.found.is_some() || self.recount
    }
}

/// The end of the first piece of `bytes` the side parser reads at once: up
/// to and with the next BEL, so a bell between characters is found where
/// it rang rather than at the end of the run.
pub(super) fn piece(bytes: &[u8]) -> usize {
    memchr::memchr(BEL, bytes).map_or(bytes.len(), |bell| bell + 1)
}

#[cfg(test)]
mod tests {
    use alacritty_terminal::vte::Parser;
    use test_case::test_case;

    use super::*;

    const TITLE: &[u8] = b"\x1b]0;one\x07";
    const OTHER_TITLE: &[u8] = b"\x1b]2;two\x1b\\";
    const DEVICE_ATTRIBUTES: &[u8] = b"\x1b[c";
    const SCHEME_QUERY: &[u8] = b"\x1b[?996n";
    const BEGIN_UPDATE: &[u8] = b"\x1b[?2026h";
    const NOTIFICATION: &[u8] = b"\x1b]9;done\x07";
    const SIXEL: &[u8] = b"\x1bPq#0;2;0;0;0#0~~@@vv\x1b\\";
    const INLINE_IMAGE: &[u8] =
        b"\x1b]1337;File=inline=1;size=2;width=2;height=1;preserveAspectRatio=0:aGk=\x07";

    fn scanned(output: &[u8]) -> Vec<Item> {
        let mut parser: Parser = Parser::new();
        let mut scan = Scan::default();
        let mut found = Vec::new();
        let mut rest = output;
        while !rest.is_empty() {
            let read = parser.advance_until_terminated(&mut scan, rest);
            found.extend(scan.found.take());
            scan.recount = false;
            rest = &rest[read..];
        }
        found
    }

    fn item(kind: Kind, bytes: &[u8]) -> Item {
        Item::new(kind, bytes.to_vec())
    }

    #[test_case(TITLE, Some(item(Kind::Title, TITLE)) ; "title_ended_by_a_bell")]
    #[test_case(OTHER_TITLE, Some(item(Kind::Title, OTHER_TITLE)) ; "title_ended_by_a_string_terminator")]
    #[test_case(b"\x1b]7;file://host/tmp\x07", Some(item(Kind::Cwd, b"\x1b]7;file://host/tmp\x07")) ; "cwd")]
    #[test_case(b"\x1b]9;4;1;50\x07", Some(item(Kind::Progress, b"\x1b]9;4;1;50\x07")) ; "progress")]
    #[test_case(NOTIFICATION, Some(item(Kind::Other, NOTIFICATION)) ; "notification")]
    #[test_case(b"\x1b]777;notify;a;b\x07", Some(item(Kind::Other, b"\x1b]777;notify;a;b\x07")) ; "notify")]
    #[test_case(b"\x1b]52;c;aGk=\x07", Some(item(Kind::Other, b"\x1b]52;c;aGk=\x07")) ; "clipboard")]
    #[test_case(b"\x1b]133;A\x07", Some(item(Kind::PromptStart, b"\x1b]133;A\x07")) ; "prompt_start")]
    #[test_case(b"\x1b]133;D;0\x07", Some(item(Kind::Prompt, b"\x1b]133;D;0\x07")) ; "command_end")]
    #[test_case(b"\x1b]11;?\x07", Some(item(Kind::Query, b"\x1b]11;?\x07")) ; "colour_query")]
    #[test_case(b"\x1b]4;1;#ff0000\x07", Some(item(Kind::Other, b"\x1b]4;1;#ff0000\x07")) ; "colour_set")]
    #[test_case(b"\x1b]8;;https://example.com\x07", None ; "hyperlink_the_emulator_keeps")]
    #[test_case(DEVICE_ATTRIBUTES, Some(item(Kind::Query, DEVICE_ATTRIBUTES)) ; "device_attributes")]
    #[test_case(SCHEME_QUERY, Some(item(Kind::Query, SCHEME_QUERY)) ; "scheme_query")]
    #[test_case(b"\x1b[?1;2031h", Some(item(Kind::Other, SCHEME_REPORTS_ON)) ; "only_scheme_reports_pass")]
    #[test_case(b"\x1b[?2031;1l", Some(item(Kind::Other, SCHEME_REPORTS_OFF)) ; "scheme_reports_disabled")]
    #[test_case(b"\x1b[>c", Some(item(Kind::Query, b"\x1b[>c")) ; "secondary_device_attributes")]
    #[test_case(b"\x1b[6n", Some(item(Kind::Query, b"\x1b[6n")) ; "cursor_report")]
    #[test_case(b"\x1b[>q", Some(item(Kind::Query, b"\x1b[>q")) ; "xtversion")]
    #[test_case(b"\x1b[?2004$p", Some(item(Kind::Query, b"\x1b[?2004$p")) ; "decrqm")]
    #[test_case(b"\x1b[14t", Some(item(Kind::Query, b"\x1b[14t")) ; "size_in_pixels")]
    #[test_case(b"\x1bP$qm\x1b\\", Some(item(Kind::Query, b"\x1bP$qm\x1b\\")) ; "decrqss")]
    #[test_case(b"\x1bP+q544e\x1b\\", Some(item(Kind::Query, b"\x1bP+q544e\x1b\\")) ; "xtgettcap")]
    #[test_case(SIXEL, Some(item(Kind::Image, SIXEL)) ; "sixel")]
    #[test_case(b"\x1bP0;1;0q\"1;1;2;6#0~~\x1b\\", Some(item(Kind::Image, b"\x1bP0;1;0q\"1;1;2;6#0~~\x1b\\")) ; "sixel_with_parameters")]
    #[test_case(INLINE_IMAGE, Some(item(Kind::Image, INLINE_IMAGE)) ; "inline_image_ended_by_a_bell")]
    #[test_case(b"\x1b]1337;File=inline=1:aGk=\x1b\\", Some(item(Kind::Image, b"\x1b]1337;File=inline=1:aGk=\x1b\\")) ; "inline_image_ended_by_a_string_terminator")]
    #[test_case(b"\x1b]1337;SetMark\x07", None ; "other_iterm2_command")]
    #[test_case(b"\x1b]1337;CurrentDir=/tmp\x07", None ; "iterm2_cwd")]
    #[test_case(b"\x1bP1$r0m\x1b\\", None ; "other_device_control_string")]
    #[test_case(b"\x07", Some(item(Kind::Bell, b"\x07")) ; "bell")]
    #[test_case(b"\x1b[4h", None ; "insert_mode")]
    #[test_case(b"\x1b[?7l", None ; "autowrap")]
    #[test_case(b"\x1b[2;10r", None ; "scroll_region")]
    #[test_case(b"\x1b[1;31m", None ; "sgr")]
    #[test_case(b"\x1b[?2026h", None ; "synchronized_update")]
    fn side_parser_passes_only_the_allowlist(output: &[u8], passed: Option<Item>) {
        assert_eq!(scanned(output), Vec::from_iter(passed));
    }

    #[test_case(b"\x1b[999S", true ; "scroll_up")]
    #[test_case(b"\x1b[999M", true ; "delete_lines")]
    #[test_case(b"\x1b[2J", true ; "erase_display")]
    #[test_case(b"\x1b[?1049l", true ; "alternate_screen")]
    #[test_case(b"\x1bc", true ; "reset")]
    #[test_case(b"\x1b[?2004h", false ; "other_mode")]
    #[test_case(b"\x1b[5T", false ; "scroll_down")]
    fn side_parser_stops_after_what_scrolls_or_switches_screens(output: &[u8], stops: bool) {
        let mut parser: Parser = Parser::new();
        let mut scan = Scan::default();
        let after = [output, b"x"].concat();

        let read = parser.advance_until_terminated(&mut scan, &after);

        assert_eq!(
            (scan.recount, read),
            (stops, if stops { output.len() } else { after.len() })
        );
    }

    #[test_case(SCHEME_REPORTS_ON ; "subscribed")]
    #[test_case(SCHEME_REPORTS_OFF ; "unsubscribed")]
    fn recovery_keeps_the_subscription_but_discards_unfinished_work(mode: &[u8]) {
        let mut parser: Parser = Parser::new();
        let mut scan = Scan::default();
        parser.advance(&mut scan, mode);
        parser.advance(&mut scan, BEGIN_UPDATE);

        let recovered = scan.recovered();
        assert_eq!(recovered.scheme_mode(), mode);
        assert!(recovered.updating.is_none());
        assert!(recovered.found.is_none());
    }

    #[test]
    fn synchronized_update_opens_and_closes() {
        let mut parser: Parser = Parser::new();
        let mut scan = Scan::default();

        parser.advance(&mut scan, BEGIN_UPDATE);
        let opened = scan.updating;
        parser.advance(&mut scan, b"\x1b[?2026l");

        assert!(opened.is_some());
        assert_eq!(scan.updating, None);
    }

    fn pending_of(items: &[Item]) -> Pending {
        let mut pending = Pending::default();
        for item in items {
            pending.push(item.clone());
        }
        pending
    }

    fn kept(pending: &Pending) -> Vec<Item> {
        pending.since(0).cloned().collect()
    }

    #[test]
    fn prompt_marks_never_coalesce_nor_reach_a_late_page() {
        let marks = [
            item(Kind::PromptStart, b"\x1b]133;A\x07"),
            item(Kind::Prompt, b"\x1b]133;C\x07"),
            item(Kind::Prompt, b"\x1b]133;D;0\x07"),
            item(Kind::PromptStart, b"\x1b]133;A\x07"),
        ];

        let pending = pending_of(&marks);

        assert_eq!(kept(&pending), marks);
        assert_eq!(pending.states().count(), 0);
    }

    #[test]
    fn bells_collapse_and_titles_coalesce_but_queries_never_do() {
        let bell = item(Kind::Bell, &[BEL]);
        let query = item(Kind::Query, DEVICE_ATTRIBUTES);
        let first_title = item(Kind::Title, TITLE);
        let last_title = item(Kind::Title, OTHER_TITLE);

        let pending = pending_of(&[
            first_title,
            bell.clone(),
            query.clone(),
            bell.clone(),
            query.clone(),
            last_title.clone(),
        ]);

        assert_eq!(kept(&pending), [query.clone(), bell, query, last_title]);
        assert_eq!(pending.states().collect::<Vec<_>>(), [OTHER_TITLE]);
    }

    #[test]
    fn past_the_cap_the_oldest_items_other_than_queries_go() {
        let query = item(Kind::Query, DEVICE_ATTRIBUTES);
        let large = item(Kind::Other, &vec![b'x'; PENDING_BYTES / 2]);
        let newest = item(Kind::Other, NOTIFICATION);

        let pending = pending_of(&[large.clone(), query.clone(), large.clone(), newest.clone()]);

        assert_eq!(kept(&pending), [query, large, newest]);
    }

    #[test_case(b"\x1b]1337;File=inline=1:", b"\x07" ; "inline_image")]
    #[test_case(b"\x1bPq", b"\x1b\\" ; "sixel")]
    fn an_image_passes_up_to_its_bound_and_not_past_it(start: &[u8], end: &[u8]) {
        let image =
            |bytes: usize| [start, &vec![b'~'; bytes - start.len() - end.len()], end].concat();
        let fitting = image(IMAGE_BYTES);

        let passed = scanned(&[fitting.as_slice(), &image(IMAGE_BYTES + 1)].concat());

        assert_eq!(passed, [item(Kind::Image, &fitting)]);
    }

    #[test]
    fn images_over_their_budget_drop_the_oldest_image_but_no_other_item() {
        let image = item(Kind::Image, &vec![b'x'; PENDING_IMAGE_BYTES / 2 + 1]);
        let newest = item(Kind::Image, &vec![b'y'; PENDING_IMAGE_BYTES / 2 + 1]);
        let full = item(Kind::Other, &vec![b'x'; PENDING_BYTES]);

        let pending = pending_of(&[image, full.clone(), newest.clone()]);

        assert_eq!(kept(&pending), [full, newest]);
    }

    #[test]
    fn a_socket_takes_only_what_came_after_what_it_took() {
        let mut pending = pending_of(&[item(Kind::Other, NOTIFICATION)]);
        let taken = pending.end();
        let query = item(Kind::Query, DEVICE_ATTRIBUTES);

        pending.push(query.clone());

        assert_eq!(pending.since(taken).cloned().collect::<Vec<_>>(), [query]);
    }
}
