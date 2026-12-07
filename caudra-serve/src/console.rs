//! The terminal `caudra serve` runs in. The block a started server prints,
//! its sign-in links and QR codes, stays redrawable while nothing printed
//! below it, so a link that signs a device in, runs out, or is spent by
//! signing out every device says so in its place.

use std::fmt::Display;
use std::io::{self, IsTerminal, Stdout, Write};
use std::sync::{Mutex, MutexGuard, PoisonError};

use crossterm::QueueableCommand;
use crossterm::cursor::MoveToPreviousLine;
use crossterm::terminal::{self, Clear, ClearType};

use crate::auth::{PairingId, PairingState};
use crate::interfaces::PairChoice;
use crate::{PAIR_HINT, READY_LINE, SIGNED_IN_LINE, qr};

const ESCAPE: char = '\x1b';
/// The last character of the colour escapes a QR code prints.
const ESCAPE_END: char = 'm';
const LOCAL_EXPIRED: &str = "This link expired. Run caudra serve for a fresh one.";
const LOCAL_CANCELLED: &str =
    "Signing out every device spent this link. Run caudra serve for a fresh one.";
const PAIR_EXPIRED: &str =
    "The links for other devices expired. Run caudra serve pair for fresh ones.";
const PAIR_CANCELLED: &str = "Signing out every device spent the links for other devices. Run caudra serve pair for fresh ones.";
const PAIR_ANOTHER: &str = "Run caudra serve pair to sign in another device.";
pub(crate) const INDENT: &str = "  ";
const COLUMN_GAP: &str = "  ";
const LOCAL_LABEL: &str = "Local";
const OTHER_DEVICES_LINE: &str =
    "Links for other devices. Each signs in one device, once, within 5 minutes:";
const QR_CODE_FOR: &str = "QR code for";
/// What a server on an address beyond loopback warns of.
pub const PLAIN_HTTP: &str = "Warning: other devices reach this server over plain HTTP, which anyone on the network between them can read and change. Outside a trusted network such as a tailnet, use caudra connect, ssh -L, or a TLS proxy such as tailscale serve.";

static CONSOLE: Mutex<Console> = Mutex::new(Console {
    ready: None,
    pinned: None,
});

/// The started server's block, and what of it is still the last thing on
/// the terminal.
struct Console {
    ready: Option<ReadyScreen>,
    pinned: Option<String>,
}

/// What a started server prints: [`READY_LINE`], the link for a browser on
/// this machine, and on an address beyond loopback, the links for other
/// devices, each set with a code of its own, so signing in here spends none
/// of them. With `qr_codes`, the QR code of the likeliest of those links and
/// [`PAIR_HINT`], or on loopback alone, the code of this machine's link.
pub struct ReadyScreen {
    local: ShownLink,
    pair: Option<PairLinks>,
    qr_codes: bool,
}

struct ShownLink {
    url: String,
    pairing: PairingId,
    state: PairingState,
}

struct PairLinks {
    links: Vec<PairChoice>,
    /// The interface and address of the first link, which the QR code shows.
    likeliest: String,
    pairing: PairingId,
    state: PairingState,
}

impl ReadyScreen {
    pub(crate) fn new(url: String, pairing: PairingId, qr_codes: bool) -> Self {
        Self {
            local: ShownLink {
                url,
                pairing,
                state: PairingState::Pending,
            },
            pair: None,
            qr_codes,
        }
    }

    pub(crate) fn with_pair_links(
        self,
        links: Vec<PairChoice>,
        likeliest: String,
        pairing: PairingId,
    ) -> Self {
        Self {
            pair: Some(PairLinks {
                links,
                likeliest,
                pairing,
                state: PairingState::Pending,
            }),
            ..self
        }
    }

    /// The pairings of the codes it shows.
    pub(crate) fn pairings(&self) -> Vec<PairingId> {
        let pair = self.pair.as_ref().map(|pair| pair.pairing.clone());
        [self.local.pairing.clone()]
            .into_iter()
            .chain(pair)
            .collect()
    }

    pub fn render(&self) -> String {
        let mut lines = vec![READY_LINE.to_owned()];
        let local = &self.local;
        let shown = match &local.state {
            PairingState::Pending => local.url.clone(),
            settled => local_line(settled),
        };
        lines.extend(aligned(&[(LOCAL_LABEL, vec![shown])]));
        let Some(pair) = &self.pair else {
            if self.qr_codes
                && local.state == PairingState::Pending
                && let Some(code) = qr::terminal(&local.url)
            {
                lines.push(code);
            }
            return lines.join("\n");
        };
        if pair.state == PairingState::Pending {
            lines.push(format!("{INDENT}{OTHER_DEVICES_LINE}"));
            let rows: Vec<_> = pair
                .links
                .iter()
                .map(|link| (link.interface.as_str(), vec![link.url.clone()]))
                .collect();
            lines.extend(
                aligned(&rows)
                    .into_iter()
                    .map(|row| format!("{INDENT}{row}")),
            );
            if self.qr_codes
                && let Some(code) = qr::terminal(&pair.links[0].url)
            {
                lines.push(format!("{INDENT}{QR_CODE_FOR} {}:\n{code}", pair.likeliest));
            }
            lines.push(format!("{INDENT}{PAIR_HINT}"));
        } else {
            lines.extend(
                pair_line(&pair.state)
                    .lines()
                    .map(|line| format!("{INDENT}{line}")),
            );
        }
        lines.push(format!("{INDENT}{PLAIN_HTTP}"));
        lines.join("\n")
    }

    /// Settles the link with `pairing` while it is pending, and the line
    /// that tells how it settled. `None` for a link it does not show.
    fn settle(&mut self, pairing: &PairingId, state: &PairingState) -> Option<String> {
        if self.local.pairing == *pairing && self.local.state == PairingState::Pending {
            self.local.state = state.clone();
            return Some(local_line(state));
        }
        let pair = self
            .pair
            .as_mut()
            .filter(|pair| pair.pairing == *pairing && pair.state == PairingState::Pending)?;
        pair.state = state.clone();
        Some(pair_line(state))
    }
}

fn signed_in_line(label: &str, address: &str) -> String {
    format!("{SIGNED_IN_LINE}: {label} from {address}")
}

fn local_line(state: &PairingState) -> String {
    match state {
        PairingState::SignedIn { label, address } => signed_in_line(label, address),
        PairingState::Cancelled => LOCAL_CANCELLED.to_owned(),
        PairingState::Pending | PairingState::Expired => LOCAL_EXPIRED.to_owned(),
    }
}

fn pair_line(state: &PairingState) -> String {
    match state {
        PairingState::SignedIn { label, address } => {
            format!("{}\n{PAIR_ANOTHER}", signed_in_line(label, address))
        }
        PairingState::Cancelled => PAIR_CANCELLED.to_owned(),
        PairingState::Pending | PairingState::Expired => PAIR_EXPIRED.to_owned(),
    }
}

/// What settling a code did to the started server's block.
enum Settled {
    /// The block does not show the code, or it settled before.
    NotShown,
    Redrawn,
    /// Something printed below the block, so this line tells instead.
    Below(String),
}

impl Console {
    /// Settles `pairing` on the started server's block, redrawn in place
    /// while it is the last thing on the terminal.
    fn settle(&mut self, pairing: &PairingId, state: &PairingState) -> Settled {
        let Some(ready) = self.ready.as_mut() else {
            return Settled::NotShown;
        };
        let Some(line) = ready.settle(pairing, state) else {
            return Settled::NotShown;
        };
        let Some(printed) = &self.pinned else {
            return Settled::Below(line);
        };
        let rendered = ready.render();
        let mut stdout = io::stdout();
        let drawn = erase(&mut stdout, printed)
            .and_then(|()| writeln!(stdout, "{rendered}"))
            .and_then(|()| stdout.flush());
        if let Err(error) = drawn {
            tracing::debug!(%error, "terminal output lost");
        }
        self.pinned = Some(rendered);
        Settled::Redrawn
    }
}

/// Prints the started server's block, kept redrawable on a terminal until
/// anything else is printed.
pub(crate) fn show_ready(ready: ReadyScreen) {
    let rendered = ready.render();
    let mut console = console();
    write_line(&mut io::stdout(), &rendered);
    console.pinned = io::stdout().is_terminal().then_some(rendered);
    console.ready = Some(ready);
}

/// Tells that a device signed in with the code `pairing` names: in place on
/// the started server's block, or as a line of its own.
pub(crate) fn signed_in(pairing: &PairingId, label: &str, address: &str) {
    let state = PairingState::SignedIn {
        label: label.to_owned(),
        address: address.to_owned(),
    };
    let mut console = console();
    if !matches!(console.settle(pairing, &state), Settled::Redrawn) {
        console.pinned = None;
        write_line(&mut io::stdout(), signed_in_line(label, address));
    }
}

/// Tells that a link of the started server's block expired or was spent
/// without a sign-in: in place, or on a terminal, as a line of its own.
pub(crate) fn settled(pairing: &PairingId, state: &PairingState) {
    let mut console = console();
    if let Settled::Below(line) = console.settle(pairing, state)
        && io::stdout().is_terminal()
    {
        write_line(&mut io::stdout(), &line);
    }
}

/// Prints `line` on the terminal the server runs in, while there is one. A
/// terminal that hung up fails every write, and the server carries on, or
/// finishes its stop, all the same.
pub fn print_line(line: impl Display) {
    let mut console = console();
    console.pinned = None;
    write_line(&mut io::stdout(), line);
}

/// Prints a warning the user must see on the server's terminal, not only in
/// its log.
pub(crate) fn print_warning(line: impl Display) {
    let mut console = console();
    console.pinned = None;
    if let Err(error) = writeln!(io::stderr(), "{line}") {
        tracing::debug!(%error, "terminal output lost");
    }
}

/// Stops redrawing the started server's block, so a question asked below it
/// stays on the terminal.
pub(crate) fn unpin() {
    console().pinned = None;
}

/// `rows` as indented lines, each label padded to the widest, and each value
/// after a label's first on a line of its own, under the first.
pub(crate) fn aligned(rows: &[(&str, Vec<String>)]) -> Vec<String> {
    let width = rows
        .iter()
        .map(|(label, _)| label.chars().count())
        .max()
        .unwrap_or_default();
    rows.iter()
        .flat_map(|(label, values)| {
            values.iter().enumerate().map(move |(index, value)| {
                let label = if index == 0 { label } else { "" };
                format!("{INDENT}{label:<width$}{COLUMN_GAP}{value}")
            })
        })
        .collect()
}

fn write_line(stdout: &mut Stdout, line: impl Display) {
    if let Err(error) = writeln!(stdout, "{line}") {
        tracing::debug!(%error, "terminal output lost");
    }
}

fn console() -> MutexGuard<'static, Console> {
    CONSOLE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Moves back to the first line of `screen` and clears from there, or when
/// the terminal is too short to hold it, leaves it and starts below.
pub fn erase(stdout: &mut Stdout, screen: &str) -> io::Result<()> {
    let fits = terminal::size().map(|(columns, height)| (screen_rows(screen, columns), height));
    if let Ok((rows, height)) = fits
        && rows < height
    {
        stdout.queue(MoveToPreviousLine(rows))?;
        stdout.queue(Clear(ClearType::FromCursorDown))?;
    } else {
        writeln!(stdout)?;
    }
    Ok(())
}

/// The terminal rows `text` takes in `columns`, counting each line's
/// wrapping and none of its colour escapes.
fn screen_rows(text: &str, columns: u16) -> u16 {
    let columns = usize::from(columns.max(1));
    let rows: usize = text
        .split('\n')
        .map(|line| visible_width(line).div_ceil(columns).max(1))
        .sum();
    u16::try_from(rows).unwrap_or(u16::MAX)
}

fn visible_width(line: &str) -> usize {
    let mut width = 0;
    let mut chars = line.chars();
    while let Some(char) = chars.next() {
        if char == ESCAPE {
            chars.by_ref().find(|char| *char == ESCAPE_END);
        } else {
            width += 1;
        }
    }
    width
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    const LOCAL_URL: &str = "http://127.0.0.1:22838/#code=local";
    const OTHER_URL: &str = "http://192.168.1.5:22838/#code=other";
    const TAILNET_URL: &str = "http://100.64.0.2:22838/#code=other";
    const LIKELIEST: &str = "eth0 (192.168.1.5)";
    const LABEL: &str = "Firefox on Android";
    const ADDRESS: &str = "192.168.1.9:51000";

    #[test_case("abc", 80, 1 ; "short_line")]
    #[test_case("abcdef", 3, 2 ; "line_that_wraps")]
    #[test_case("abc\n\nde", 80, 3 ; "empty_line_takes_a_row")]
    #[test_case("\x1b[30;107mabcd\x1b[0m", 4, 1 ; "colour_escapes_take_no_columns")]
    fn screen_takes_a_row_per_line_and_per_wrap(text: &str, columns: u16, rows: u16) {
        assert_eq!(screen_rows(text, columns), rows);
    }

    #[test]
    fn aligned_rows_put_each_further_value_under_the_first() {
        let rows = [
            ("Hubs", vec!["box:443".to_owned(), "laptop:443".to_owned()]),
            ("Reaches", vec!["/work".to_owned()]),
        ];

        assert_eq!(
            aligned(&rows),
            [
                "  Hubs     box:443",
                "           laptop:443",
                "  Reaches  /work"
            ]
        );
    }

    fn pairing(name: &str) -> PairingId {
        PairingId::try_from(format!("{name:A<43}")).unwrap()
    }

    fn links() -> Vec<PairChoice> {
        vec![
            PairChoice {
                interface: "eth0".to_owned(),
                address: "192.168.1.5:22838".to_owned(),
                url: OTHER_URL.to_owned(),
            },
            PairChoice {
                interface: "tailscale0".to_owned(),
                address: "100.64.0.2:22838".to_owned(),
                url: TAILNET_URL.to_owned(),
            },
        ]
    }

    /// The block a started server prints, its local line and the lines in
    /// place of the links for other devices given.
    fn block(local: &str, other_devices: &[&str]) -> String {
        [READY_LINE.to_owned(), format!("  Local  {local}")]
            .into_iter()
            .chain(other_devices.iter().map(|line| format!("  {line}")))
            .chain([format!("  {PLAIN_HTTP}")])
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn screen(pair: bool, qr_codes: bool) -> ReadyScreen {
        let screen = ReadyScreen::new(LOCAL_URL.to_owned(), pairing("local"), qr_codes);
        match pair {
            true => screen.with_pair_links(links(), LIKELIEST.to_owned(), pairing("pair")),
            false => screen,
        }
    }

    fn signed_in() -> PairingState {
        PairingState::SignedIn {
            label: LABEL.to_owned(),
            address: ADDRESS.to_owned(),
        }
    }

    #[test]
    fn pending_links_line_up_under_their_interfaces() {
        let printed = screen(true, false).render();

        assert_eq!(
            printed,
            block(
                LOCAL_URL,
                &[
                    OTHER_DEVICES_LINE,
                    &format!("  eth0        {OTHER_URL}"),
                    &format!("  tailscale0  {TAILNET_URL}"),
                    PAIR_HINT,
                ]
            )
        );
    }

    #[test]
    fn a_loopback_server_prints_its_own_link_alone() {
        let printed = screen(false, false).render();

        assert_eq!(printed, format!("{READY_LINE}\n  Local  {LOCAL_URL}"));
    }

    #[test_case(false ; "loopback_alone")]
    #[test_case(true ; "other_interfaces")]
    fn a_qr_code_shows_while_its_link_is_pending(pair: bool) {
        let mut ready = screen(pair, true);
        let shown = match pair {
            true => OTHER_URL,
            false => LOCAL_URL,
        };
        let code = qr::terminal(shown).unwrap();
        assert!(ready.render().contains(&code));

        let settled = match pair {
            true => pairing("pair"),
            false => pairing("local"),
        };
        ready.settle(&settled, &PairingState::Expired);

        assert!(!ready.render().contains(&code));
    }

    #[test_case(signed_in(), signed_in_line(LABEL, ADDRESS) ; "signed_in")]
    #[test_case(PairingState::Expired, LOCAL_EXPIRED.to_owned() ; "expired")]
    #[test_case(PairingState::Cancelled, LOCAL_CANCELLED.to_owned() ; "cancelled")]
    fn a_settled_local_link_says_how_in_its_place(state: PairingState, line: String) {
        let mut ready = screen(true, false);

        let told = ready.settle(&pairing("local"), &state);

        assert_eq!(told.as_deref(), Some(line.as_str()));
        assert!(
            ready.render().starts_with(&format!(
                "{READY_LINE}\n  Local  {line}\n  {OTHER_DEVICES_LINE}"
            )),
            "{}",
            ready.render()
        );
    }

    #[test_case(signed_in(), &[&signed_in_line(LABEL, ADDRESS), PAIR_ANOTHER] ; "signed_in")]
    #[test_case(PairingState::Expired, &[PAIR_EXPIRED] ; "expired")]
    #[test_case(PairingState::Cancelled, &[PAIR_CANCELLED] ; "cancelled")]
    fn settled_links_for_other_devices_say_how_and_name_serve_pair(
        state: PairingState,
        lines: &[&str],
    ) {
        let mut ready = screen(true, true);

        ready.settle(&pairing("pair"), &state);

        assert_eq!(ready.render(), block(LOCAL_URL, lines));
    }

    #[test]
    fn a_link_settles_once_and_others_never() {
        let mut ready = screen(true, false);

        assert!(ready.settle(&pairing("other"), &signed_in()).is_none());
        assert!(ready.settle(&pairing("local"), &signed_in()).is_some());
        assert!(
            ready
                .settle(&pairing("local"), &PairingState::Expired)
                .is_none()
        );
    }
}
