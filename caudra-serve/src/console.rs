//! The terminal `caudra serve` or `caudra node` runs in. The block a started
//! server prints, its sign-in links and QR codes, stays redrawable while
//! nothing printed below it, so a link that signs a device in, runs out, or
//! is spent by signing out every device says so in its place. A started
//! node's block redraws its hub rows the same way.

mod node;

use std::ffi::OsString;
use std::fmt::Display;
use std::io::{self, IsTerminal, Stdout, Write};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};

use crossterm::QueueableCommand;
use crossterm::cursor::MoveToPreviousLine;
use crossterm::style::Stylize;
use crossterm::terminal::{self, Clear, ClearType};

use crate::auth::{PairingId, PairingState};
use crate::interfaces::PairChoice;
use crate::{PAIR_HINT, READY_LINE, SIGNED_IN_LINE, VERSION, qr};

pub(crate) use node::{HubRow, NodeScreen};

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
const OPEN_LABEL: &str = "Open";
const BOOKMARK_LABEL: &str = "Bookmark";
const PROJECT_LABEL: &str = "Project";
const PROJECT_ADDED: &str = "Added as your first project";
const VERSION_SEPARATOR: &str = " · ";
const OPENED: &str = "Opened in your browser";
const ONE_BROWSER: &str = "The link signs in one browser, once, within 5 minutes.";
const KEYS: &str = "o open in browser · p sign in another device · r restart · q quit";
const SERVER_STARTING: &str = "Starting Caudra server…";
const NODE_STARTING: &str = "Starting Caudra node…";
/// Set to anything but empty, turns colour off.
const NO_COLOR: &str = "NO_COLOR";
const OTHER_DEVICES_LINE: &str =
    "Links for other devices. Each signs in one device, once, within 5 minutes:";
const QR_CODE_FOR: &str = "QR code for";
/// What a server on an address beyond loopback warns of.
pub const PLAIN_HTTP: &str = "Warning: other devices reach this server over plain HTTP, which anyone on the network between them can read and change. Outside a trusted network such as a tailnet, use caudra connect, ssh -L, or a TLS proxy such as tailscale serve.";

/// How a started server's block looks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    /// What scripts read, with no colour, QR code, or key hint.
    Plain,
    /// A terminal's: the version, a link to bookmark, a QR code for other
    /// devices, and with `keys`, the keys that drive the server.
    Styled { colour: bool, keys: bool },
}

/// What a terminal says is starting until its block shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Starting {
    Server,
    Node,
}

/// Whether a terminal shows colour, which a non-empty `NO_COLOR` in `env`
/// turns off.
pub fn colour(env: impl Fn(&str) -> Option<OsString>) -> bool {
    env(NO_COLOR).is_none_or(|value| value.is_empty())
}

/// Styles text, or with colour off, leaves it as it is.
#[derive(Clone, Copy)]
struct Paint {
    colour: bool,
}

impl Paint {
    fn bold(self, text: &str) -> String {
        self.styled(text, |text| text.bold().to_string())
    }

    fn dim(self, text: &str) -> String {
        self.styled(text, |text| text.dim().to_string())
    }

    fn warning(self, text: &str) -> String {
        self.styled(text, |text| text.yellow().to_string())
    }

    fn styled(self, text: &str, style: impl FnOnce(&str) -> String) -> String {
        match self.colour {
            true => style(text),
            false => text.to_owned(),
        }
    }
}

static CONSOLE: Mutex<Console> = Mutex::new(Console {
    ready: None,
    node: None,
    pinned: None,
});

/// The started server's or node's block, and what of it is still the last
/// thing on the terminal.
struct Console {
    ready: Option<ReadyScreen>,
    node: Option<NodeScreen>,
    pinned: Option<String>,
}

/// What a started server prints: [`READY_LINE`], the link for a browser on
/// this machine, and on an address beyond loopback, the links for other
/// devices, each set with a code of its own, so signing in here spends none
/// of them, and [`PAIR_HINT`]. [`Look::Styled`] adds the server's address to
/// bookmark and the QR code of the likeliest link for other devices.
pub struct ReadyScreen {
    local: ShownLink,
    /// The server's address, without a code.
    bookmark: String,
    /// Whether a browser was sent the local link.
    opened: bool,
    /// The project the server added from the folder it started in.
    added: Option<PathBuf>,
    pair: Option<PairLinks>,
    look: Look,
}

struct ShownLink {
    url: String,
    pairing: PairingId,
    state: PairingState,
}

struct PairLinks {
    links: Vec<PairChoice>,
    pairing: PairingId,
    state: PairingState,
}

impl ReadyScreen {
    pub(crate) fn new(url: String, bookmark: String, pairing: PairingId, look: Look) -> Self {
        Self {
            local: ShownLink {
                url,
                pairing,
                state: PairingState::Pending,
            },
            bookmark,
            opened: false,
            added: None,
            pair: None,
            look,
        }
    }

    pub(crate) fn with_pair_links(self, links: Vec<PairChoice>, pairing: PairingId) -> Self {
        Self {
            pair: Some(PairLinks {
                links,
                pairing,
                state: PairingState::Pending,
            }),
            ..self
        }
    }

    /// The link that signs a browser on this machine in.
    pub fn local_url(&self) -> &str {
        &self.local.url
    }

    /// Notes that a browser was sent the local link.
    pub fn opened(self) -> Self {
        Self {
            opened: true,
            ..self
        }
    }

    /// Notes the root of the project the server added, if it added one.
    pub fn added_project(self, added: Option<PathBuf>) -> Self {
        Self { added, ..self }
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
        match self.look {
            Look::Plain => self.plain(),
            Look::Styled { colour, keys } => self.styled(Paint { colour }, keys),
        }
    }

    fn plain(&self) -> String {
        let local = &self.local;
        let shown = match &local.state {
            PairingState::Pending => local.url.clone(),
            settled => local_line(settled),
        };
        let mut lines = vec![READY_LINE.to_owned()];
        lines.extend(aligned(&[(LOCAL_LABEL, vec![shown])]));
        if let Some(pair) = &self.pair {
            lines.extend(pair_lines(pair, false));
            lines.push(format!("{INDENT}{PLAIN_HTTP}"));
        }
        lines.join("\n")
    }

    fn styled(&self, paint: Paint, keys: bool) -> String {
        let local = &self.local;
        let open = match &local.state {
            PairingState::Pending if self.opened => vec![local.url.clone(), paint.dim(OPENED)],
            PairingState::Pending => vec![local.url.clone()],
            settled => vec![local_line(settled)],
        };
        let mut lines = vec![paint.bold(&format!("{READY_LINE}{VERSION_SEPARATOR}{VERSION}"))];
        let added = self.added.as_ref().map(|root| {
            (
                PROJECT_LABEL,
                vec![root.display().to_string(), paint.dim(PROJECT_ADDED)],
            )
        });
        let rows: Vec<_> = [
            (OPEN_LABEL, open),
            (BOOKMARK_LABEL, vec![paint.dim(&self.bookmark)]),
        ]
        .into_iter()
        .chain(added)
        .collect();
        lines.extend(aligned(&rows));
        if local.state == PairingState::Pending {
            lines.push(format!("{INDENT}{}", paint.dim(ONE_BROWSER)));
        }
        if let Some(pair) = &self.pair {
            lines.extend(pair_lines(pair, true));
            lines.push(format!("{INDENT}{}", paint.warning(PLAIN_HTTP)));
        }
        if keys {
            lines.push(String::new());
            lines.push(format!("{INDENT}{}", paint.dim(KEYS)));
        }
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

/// The links for other devices while pending, else how they settled.
fn pair_lines(pair: &PairLinks, qr_code: bool) -> Vec<String> {
    let lines = match pair.state {
        PairingState::Pending => other_devices(&pair.links, qr_code),
        _ => pair_line(&pair.state).lines().map(str::to_owned).collect(),
    };
    indented(lines)
}

/// The lines that offer `links` to other devices, with `qr_code`, the QR
/// code of the first.
fn other_devices(links: &[PairChoice], qr_code: bool) -> Vec<String> {
    let rows: Vec<_> = links
        .iter()
        .map(|link| (link.interface.as_str(), vec![link.url.clone()]))
        .collect();
    let mut lines = vec![OTHER_DEVICES_LINE.to_owned()];
    lines.extend(aligned(&rows));
    if qr_code
        && let Some(first) = links.first()
        && let Some(code) = qr::terminal(&first.url)
    {
        lines.push(format!(
            "{QR_CODE_FOR} {} ({}):\n{code}",
            first.interface,
            first.host()
        ));
    }
    lines.push(PAIR_HINT.to_owned());
    lines
}

fn indented(lines: Vec<String>) -> Vec<String> {
    lines
        .into_iter()
        .map(|line| format!("{INDENT}{line}"))
        .collect()
}

/// What the server's terminal shows when asked for links for other
/// devices: each of `links` and the QR code of the first.
pub fn pair_block(links: &[PairChoice]) -> String {
    indented(other_devices(links, true)).join("\n")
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
        let rendered = ready.render();
        match self.redraw(rendered) {
            true => Settled::Redrawn,
            false => Settled::Below(line),
        }
    }

    /// Prints `rendered` in place of the starting line, kept redrawable on
    /// a terminal until anything else is printed.
    fn pin(&mut self, rendered: String) {
        let mut stdout = io::stdout();
        if let Some(starting) = self.pinned.take()
            && let Err(error) = erase(&mut stdout, &starting)
        {
            tracing::debug!(%error, "terminal output lost");
        }
        write_line(&mut stdout, &rendered);
        self.pinned = stdout.is_terminal().then_some(rendered);
    }

    /// Draws `rendered` over the pinned block, `false` once something
    /// printed below it.
    fn redraw(&mut self, rendered: String) -> bool {
        let Some(printed) = &self.pinned else {
            return false;
        };
        let mut stdout = io::stdout();
        let drawn = erase(&mut stdout, printed)
            .and_then(|()| writeln!(stdout, "{rendered}"))
            .and_then(|()| stdout.flush());
        if let Err(error) = drawn {
            tracing::debug!(%error, "terminal output lost");
        }
        self.pinned = Some(rendered);
        true
    }
}

/// Says on a terminal that the server or node is starting, a line its
/// started block takes the place of while nothing printed below it.
pub fn show_starting(colour: bool, starting: Starting) {
    let line = Paint { colour }.dim(match starting {
        Starting::Server => SERVER_STARTING,
        Starting::Node => NODE_STARTING,
    });
    let mut console = console();
    write_line(&mut io::stdout(), &line);
    console.pinned = Some(line);
}

/// Prints the started server's block, kept redrawable on a terminal until
/// anything else is printed.
pub(crate) fn show_ready(ready: ReadyScreen) {
    let rendered = ready.render();
    let mut console = console();
    console.pin(rendered);
    console.ready = Some(ready);
}

/// Prints the started node's block, kept redrawable on a terminal until
/// anything else is printed.
pub(crate) fn show_node(screen: NodeScreen) {
    let rendered = screen.render();
    let mut console = console();
    console.pin(rendered);
    console.node = Some(screen);
}

/// Shows the started node's links as `hubs` say they stand now: in place on
/// its block, or on a terminal, a line for each hub whose link changed.
pub(crate) fn node_hubs(hubs: Vec<HubRow>) {
    let mut console = console();
    let Some(screen) = console.node.as_mut() else {
        return;
    };
    let changed = screen.update(hubs);
    if changed.is_empty() {
        return;
    }
    let rendered = screen.render();
    if console.redraw(rendered) || !io::stdout().is_terminal() {
        return;
    }
    for line in changed {
        write_line(&mut io::stdout(), line);
    }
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
pub fn print_warning(line: impl Display) {
    let mut console = console();
    console.pinned = None;
    if let Err(error) = writeln!(io::stderr(), "{line}") {
        tracing::debug!(%error, "terminal output lost");
    }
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

    const BOOKMARK: &str = "http://127.0.0.1:22838";
    const UNCOLOURED: Look = Look::Styled {
        colour: false,
        keys: true,
    };

    fn screen(pair: bool, look: Look) -> ReadyScreen {
        let screen = ReadyScreen::new(
            LOCAL_URL.to_owned(),
            BOOKMARK.to_owned(),
            pairing("local"),
            look,
        );
        match pair {
            true => screen.with_pair_links(links(), pairing("pair")),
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
        let printed = screen(true, Look::Plain).render();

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
        let printed = screen(false, Look::Plain).render();

        assert_eq!(printed, format!("{READY_LINE}\n  Local  {LOCAL_URL}"));
    }

    #[test]
    fn a_terminal_shows_the_link_to_open_the_address_to_bookmark_and_the_keys() {
        let printed = screen(false, UNCOLOURED).render();

        assert_eq!(
            printed,
            [
                format!("{READY_LINE} · {VERSION}"),
                format!("  Open      {LOCAL_URL}"),
                format!("  Bookmark  {BOOKMARK}"),
                format!("  {ONE_BROWSER}"),
                String::new(),
                format!("  {KEYS}"),
            ]
            .join("\n")
        );
    }

    #[test]
    fn an_added_project_shows_on_a_terminal_alone() {
        const ROOT: &str = "/home/me/app";

        let styled = screen(false, UNCOLOURED)
            .added_project(Some(PathBuf::from(ROOT)))
            .render();
        let plain = screen(false, Look::Plain)
            .added_project(Some(PathBuf::from(ROOT)))
            .render();

        assert!(
            styled.contains(&format!(
                "  Bookmark  {BOOKMARK}\n  Project   {ROOT}\n            {PROJECT_ADDED}\n"
            )),
            "{styled}"
        );
        assert_eq!(plain, screen(false, Look::Plain).render());
    }

    #[test]
    fn a_terminal_without_keys_shows_no_key_hint() {
        let printed = screen(
            false,
            Look::Styled {
                colour: false,
                keys: false,
            },
        )
        .render();

        assert!(printed.ends_with(ONE_BROWSER), "{printed}");
    }

    #[test]
    fn an_opened_link_says_so_under_it_until_it_settles() {
        let mut ready = screen(false, UNCOLOURED).opened();
        assert!(
            ready
                .render()
                .contains(&format!("  Open      {LOCAL_URL}\n            {OPENED}\n")),
            "{}",
            ready.render()
        );

        ready.settle(&pairing("local"), &signed_in());

        let printed = ready.render();
        assert!(
            printed.contains(&format!("  Open      {}\n", signed_in_line(LABEL, ADDRESS))),
            "{printed}"
        );
        assert!(!printed.contains(OPENED) && !printed.contains(ONE_BROWSER));
    }

    #[test]
    fn a_terminal_adds_a_qr_code_and_the_warning_for_other_devices() {
        let printed = screen(true, UNCOLOURED).render();

        let code = qr::terminal(OTHER_URL).unwrap();
        assert!(
            printed.contains(&format!("  {QR_CODE_FOR} {LIKELIEST}:\n{code}")),
            "{printed}"
        );
        assert!(printed.contains(&format!("  {PLAIN_HTTP}\n\n  {KEYS}")));
    }

    #[test]
    fn a_settled_link_for_other_devices_drops_its_qr_code() {
        let mut ready = screen(true, UNCOLOURED);

        ready.settle(&pairing("pair"), &PairingState::Expired);

        let printed = ready.render();
        assert!(!printed.contains(QR_CODE_FOR), "{printed}");
        assert!(
            printed.contains(&format!("  {PAIR_EXPIRED}\n")),
            "{printed}"
        );
    }

    #[test_case(false ; "loopback_alone")]
    #[test_case(true ; "other_interfaces")]
    fn the_plain_block_never_shows_a_qr_code(pair: bool) {
        let printed = screen(pair, Look::Plain).render();

        assert!(!printed.contains(QR_CODE_FOR) && !printed.contains(ESCAPE));
    }

    #[test]
    fn colour_styles_the_title_and_dims_the_rest() {
        let paint = Paint { colour: true };
        let printed = screen(
            true,
            Look::Styled {
                colour: true,
                keys: true,
            },
        )
        .render();

        let title = format!("{READY_LINE} · {VERSION}");
        assert!(printed.starts_with(&paint.bold(&title)), "{printed}");
        for styled in [
            paint.dim(BOOKMARK),
            paint.dim(ONE_BROWSER),
            paint.warning(PLAIN_HTTP),
            paint.dim(KEYS),
        ] {
            assert!(printed.contains(&styled), "{printed}");
        }
    }

    #[test_case(None, true ; "unset")]
    #[test_case(Some(""), true ; "empty")]
    #[test_case(Some("1"), false ; "set")]
    fn no_color_set_to_anything_turns_colour_off(no_color: Option<&str>, shown: bool) {
        let env = |name: &str| {
            (name == NO_COLOR)
                .then_some(no_color)
                .flatten()
                .map(OsString::from)
        };

        assert_eq!(colour(env), shown);
    }

    #[test]
    fn without_colour_nothing_is_styled() {
        let paint = Paint { colour: false };

        assert_eq!(
            [paint.bold(KEYS), paint.dim(KEYS), paint.warning(KEYS)],
            [KEYS; 3]
        );
    }

    #[test]
    fn the_pair_block_offers_every_link_and_the_first_ones_qr_code() {
        let printed = pair_block(&links());

        let code = qr::terminal(OTHER_URL).unwrap();
        assert!(printed.starts_with(&format!("  {OTHER_DEVICES_LINE}")));
        assert!(printed.contains(&format!("  tailscale0  {TAILNET_URL}")));
        assert!(printed.contains(&code));
        assert!(printed.ends_with(PAIR_HINT));
    }

    #[test_case(signed_in(), signed_in_line(LABEL, ADDRESS) ; "signed_in")]
    #[test_case(PairingState::Expired, LOCAL_EXPIRED.to_owned() ; "expired")]
    #[test_case(PairingState::Cancelled, LOCAL_CANCELLED.to_owned() ; "cancelled")]
    fn a_settled_local_link_says_how_in_its_place(state: PairingState, line: String) {
        let mut ready = screen(true, Look::Plain);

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
        let mut ready = screen(true, Look::Plain);

        ready.settle(&pairing("pair"), &state);

        assert_eq!(ready.render(), block(LOCAL_URL, lines));
    }

    #[test]
    fn a_link_settles_once_and_others_never() {
        let mut ready = screen(true, Look::Plain);

        assert!(ready.settle(&pairing("other"), &signed_in()).is_none());
        assert!(ready.settle(&pairing("local"), &signed_in()).is_some());
        assert!(
            ready
                .settle(&pairing("local"), &PairingState::Expired)
                .is_none()
        );
    }
}
