use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use caudra_grab::grab_scope;
use crossterm::event::{KeyEvent, MouseEvent, MouseEventKind};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

use crate::components::docs_link::DocsTopic;
use crate::components::modal::{CHROME_LINES, Modal};
use crate::components::scrollbar::{Scrollbar, ScrollbarMouse};
use crate::components::{ModalScroll, Overlay, escape_terminal_controls};
use crate::theme::{self, Theme};

pub(crate) const TITLE: &str = " Link ";
const WIDTH_PERCENT: u16 = 60;
const PHONE_PERCENT: u16 = 100;
const PHONE_TITLE: &str = " Pair a phone ";
pub(crate) const PHONE_LOADING: &str = "Getting a pairing code…";
const PHONE_SETUP: &str =
    "Run caudra mobile setup on this computer to start a server your phone can reach.";
const PHONE_RESIZE: &str = "Enlarge the terminal or run caudra serve pair to see the code.";
const MAX_HEIGHT_PERCENT: u16 = 82;
const H_PAD: u16 = 2;
const H_PAD_STEP_WIDTH: u16 = 16;
const LABEL_PREFIX: &str = "ADE · ";
const PRIVATE: &str = "private";
const OFF: &str = "off";
const PAUSED: &str = "paused";
const OFFLINE: &str = "offline";
const HUB_SEPARATOR: &str = " · ";
const OVER: &str = " over ";
const COLUMN_GAP: &str = "  ";
const HUBS_SECTION: &str = "Hubs";
const NODE_SECTION: &str = "Node";
const NODE_LABEL: &str = "caudra node";
const NODE_CONNECTED: &str = "connected";
const ROOTS: &str = "Roots";
const SERVICES: &str = "Services";
const PERMISSION_CAP: &str = "Permission cap";
const NEW_SESSIONS: &str = "New sessions";
const POLICY_LABELS: [&str; 4] = [ROOTS, SERVICES, PERMISSION_CAP, NEW_SESSIONS];
const NONE: &str = "none";
const ALLOWED: &str = "allowed";
const NOT_ALLOWED: &str = "not allowed";
const LIST_SEPARATOR: &str = ", ";
pub(crate) const NO_NODE: &str =
    "No caudra node runs for this state. Start caudra node to reach paired hubs.";
pub(crate) const NODE_UNSUPPORTED: &str =
    "A TUI on Windows links to no hub. caudra node links this machine to paired hubs.";
pub(crate) const LINK_UNAVAILABLE: &str =
    "Linking is unavailable in this TUI; check its startup warnings";
pub(crate) const PRIVATE_TAB: &str = "This tab is private. /link public shares it again.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkCondition {
    Off,
    Paused,
    Offline,
    Connected,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HubPhase {
    Connecting,
    Connected,
    Off,
    Revoked,
    Removed,
    Failed(String),
}

impl HubPhase {
    fn label(&self) -> &str {
        match self {
            Self::Connecting => "connecting",
            Self::Connected => "connected",
            Self::Off => OFF,
            Self::Revoked => "revoked",
            Self::Removed => "removed",
            Self::Failed(error) => error,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkedHub {
    pub label: String,
    pub phase: HubPhase,
    pub clients: usize,
    /// The network a connected link crosses, such as the relay.
    pub path: Option<&'static str>,
    /// What carries a connected link over the network, such as QUIC.
    pub transport: Option<&'static str>,
}

impl LinkedHub {
    fn state(&self) -> String {
        let phase = escape_terminal_controls(self.phase.label());
        let over: Vec<&str> = self.path.into_iter().chain(self.transport).collect();
        if over.is_empty() {
            return phase;
        }
        format!("{phase}{OVER}{}", over.join(HUB_SEPARATOR))
    }
}

/// The link to the `caudra node` of the TUI's state, the only way its
/// sessions reach paired hubs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeLink {
    Connected {
        clients: usize,
    },
    /// The TUI's linking is off.
    Off,
    /// No node runs for the state, so the TUI looks for one quietly.
    Missing,
    /// The platform gives a TUI no way to reach a node.
    Unsupported,
}

impl NodeLink {
    fn clients(&self) -> usize {
        match self {
            Self::Connected { clients } => *clients,
            Self::Off | Self::Missing | Self::Unsupported => 0,
        }
    }

    fn line(&self) -> String {
        match self {
            Self::Connected { clients } => {
                format!("{NODE_LABEL}: {NODE_CONNECTED}, {}", client_count(*clients))
            }
            Self::Off => format!("{NODE_LABEL}: {OFF}"),
            Self::Missing => NO_NODE.to_owned(),
            Self::Unsupported => NODE_UNSUPPORTED.to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkStatus {
    pub condition: LinkCondition,
    pub node: NodeLink,
    pub hubs: Vec<LinkedHub>,
    pub roots: Vec<PathBuf>,
    pub services: Vec<String>,
    pub permission_cap: String,
    pub allow_new_sessions: bool,
    /// Set per tab: the process's links do not know which tab is looking.
    pub private: bool,
    /// Whether a client ever connected to this process. The chip waits for
    /// the first one and stays after it leaves.
    pub clients_seen: bool,
}

/// Remembers, for one process, whether any hub ever had a client.
#[derive(Default)]
pub struct ClientsSeen(AtomicBool);

impl ClientsSeen {
    pub fn note(&self, status: LinkStatus) -> LinkStatus {
        let connected = status.clients() > 0;
        let clients_seen = self.0.fetch_or(connected, Ordering::Relaxed) || connected;
        LinkStatus {
            clients_seen,
            ..status
        }
    }
}

impl LinkStatus {
    fn clients(&self) -> usize {
        self.node.clients() + self.hubs.iter().map(|hub| hub.clients).sum::<usize>()
    }

    /// The status bar chip. A private tab says so whatever the links are
    /// doing, because nothing reaches it either way.
    pub fn label(&self) -> String {
        if self.private {
            format!("{LABEL_PREFIX}{PRIVATE}")
        } else {
            self.condition_label()
        }
    }

    fn condition_label(&self) -> String {
        let condition = match self.condition {
            LinkCondition::Off => OFF.to_owned(),
            LinkCondition::Paused => PAUSED.to_owned(),
            LinkCondition::Offline => OFFLINE.to_owned(),
            LinkCondition::Connected => client_count(self.clients()),
        };
        format!("{LABEL_PREFIX}{condition}")
    }

    /// What the chip's tooltip shows: the node's connection and each hub's.
    /// The policy waits for the modal a click opens.
    pub(crate) fn summary(&self) -> String {
        let mut lines = vec![self.node.line()];
        lines.extend(self.hubs.iter().map(|hub| {
            format!(
                "{}: {}, {}",
                escape_terminal_controls(&hub.label),
                hub.state(),
                client_count(hub.clients)
            )
        }));
        if self.private {
            lines.push(PRIVATE_TAB.to_owned());
        }
        lines.join("\n")
    }
}

fn client_count(clients: usize) -> String {
    match clients {
        1 => "1 client".to_owned(),
        count => format!("{count} clients"),
    }
}

/// Reads the tab's current [`LinkStatus`] on every frame rather than keeping a
/// copy, so a change in the links shows while it is open.
pub struct LinkModal {
    open: bool,
    phone: Option<PhoneCode>,
    scroll: ModalScroll,
    scrollbar: Scrollbar,
    popup: Rect,
}

enum PhoneCode {
    Loading,
    Unavailable,
    Ready(String),
}

impl LinkModal {
    pub fn new() -> Self {
        Self {
            open: false,
            phone: None,
            scroll: ModalScroll::new_top(),
            scrollbar: Scrollbar::default(),
            popup: Rect::default(),
        }
    }

    pub fn open(&mut self) {
        self.phone = None;
        self.open = true;
        self.scroll.reset();
    }

    pub fn close(&mut self) {
        self.phone = None;
        self.open = false;
        self.scroll.reset();
        self.scrollbar = Scrollbar::default();
        self.popup = Rect::default();
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub(crate) fn showing_phone(&self) -> bool {
        self.phone.is_some()
    }

    pub(crate) fn load_phone(&mut self) {
        self.open();
        self.phone = Some(PhoneCode::Loading);
    }

    pub(crate) fn phone(&mut self, code: Option<String>) {
        self.open();
        self.phone = Some(code.map_or(PhoneCode::Unavailable, PhoneCode::Ready));
    }

    pub fn contains(&self, pos: Position) -> bool {
        self.popup.contains(pos)
    }

    pub fn handle_key(&mut self, key_event: KeyEvent) {
        if !self.scroll.handle_key(key_event) {
            self.close();
        }
    }

    pub fn scroll(&mut self, delta: i32) {
        self.scroll.scroll(delta);
    }

    pub fn handle_mouse(&mut self, event: MouseEvent) {
        match self.scrollbar.handle(&event) {
            ScrollbarMouse::Ignored => {}
            ScrollbarMouse::Consumed => return,
            ScrollbarMouse::ScrollTo(top) => {
                self.scroll.scroll_to(top as u16);
                return;
            }
        }
        match event.kind {
            MouseEventKind::ScrollUp => self.scroll(-1),
            MouseEventKind::ScrollDown => self.scroll(1),
            _ => {}
        }
    }

    pub fn view(&mut self, frame: &mut Frame, area: Rect, status: Option<&LinkStatus>) -> Rect {
        if !self.open {
            return Rect::default();
        }
        grab_scope!("link_modal", area);

        let theme = theme::current();
        let width_percent = if self.showing_phone() {
            PHONE_PERCENT
        } else {
            WIDTH_PERCENT
        };
        let height_percent = if self.showing_phone() {
            PHONE_PERCENT
        } else {
            MAX_HEIGHT_PERCENT
        };
        let content_width = content_width(area, width_percent);
        let (title, lines) = match (&self.phone, status) {
            (Some(PhoneCode::Loading), _) => (PHONE_TITLE, vec![Line::from(PHONE_LOADING)]),
            (Some(PhoneCode::Unavailable), _) => (PHONE_TITLE, vec![Line::from(PHONE_SETUP)]),
            (Some(PhoneCode::Ready(code)), _)
                if code
                    .lines()
                    .any(|line| line.width() > usize::from(content_width))
                    || code.lines().count()
                        > usize::from(area.height.saturating_sub(CHROME_LINES)) =>
            {
                (PHONE_TITLE, vec![Line::from(PHONE_RESIZE)])
            }
            (Some(PhoneCode::Ready(code)), _) => (
                PHONE_TITLE,
                code.lines()
                    .map(|line| {
                        Line::from(Span::styled(
                            line.to_owned(),
                            Style::new().fg(Color::Black).bg(Color::White),
                        ))
                    })
                    .collect(),
            ),
            (None, Some(status)) => (TITLE, build_lines(status, &theme)),
            (None, None) => return Rect::default(),
        };
        let paragraph = Paragraph::new(lines.clone()).wrap(Wrap { trim: false });
        let total = u16::try_from(paragraph.line_count(content_width.max(1)))
            .unwrap_or(u16::MAX)
            .min(u16::MAX.saturating_sub(CHROME_LINES));
        let modal = Modal {
            title,
            width_percent,
            max_height_percent: height_percent,
        };
        let (popup, inner) = modal.render(frame, area, total);
        let horizontal_padding = horizontal_padding(inner.width);
        let padded = Rect {
            x: inner.x.saturating_add(horizontal_padding),
            width: inner
                .width
                .saturating_sub(horizontal_padding.saturating_mul(2)),
            ..inner
        };
        self.scroll.update_dimensions(total, padded.height);
        let offset = self.scroll.offset();
        frame.render_widget(
            Paragraph::new(lines)
                .style(Style::new().fg(theme.foreground))
                .wrap(Wrap { trim: false })
                .scroll((offset, 0)),
            padded,
        );
        self.scrollbar.draw(frame, inner, total, offset);

        self.popup = popup;
        popup
    }
}

impl Default for LinkModal {
    fn default() -> Self {
        Self::new()
    }
}

impl Overlay for LinkModal {
    fn docs_topic(&self) -> Option<DocsTopic> {
        Some(DocsTopic::Link)
    }

    fn is_open(&self) -> bool {
        self.open
    }

    fn close(&mut self) {
        self.close();
    }
}

fn build_lines(status: &LinkStatus, theme: &Theme) -> Vec<Line<'static>> {
    let mut lines = vec![
        Line::from(Span::styled(status.condition_label(), theme.accent)),
        Line::default(),
    ];
    lines.extend(node_lines(&status.node, theme));
    if !status.hubs.is_empty() {
        lines.push(Line::default());
        lines.extend(hub_lines(&status.hubs, theme));
    }
    lines.push(Line::default());
    lines.extend(policy_lines(status, theme));
    if status.private {
        lines.push(Line::default());
        lines.push(Line::from(Span::styled(PRIVATE_TAB, theme.status_dim)));
    }
    lines
}

fn node_lines(node: &NodeLink, theme: &Theme) -> Vec<Line<'static>> {
    let state = match node {
        NodeLink::Connected { clients } => Line::from(vec![
            Span::raw(format!("{COLUMN_GAP}{NODE_LABEL}{COLUMN_GAP}")),
            Span::styled(NODE_CONNECTED, theme.tool_success),
            Span::styled(
                format!("{HUB_SEPARATOR}{}", client_count(*clients)),
                theme.status_dim,
            ),
        ]),
        NodeLink::Off => Line::from(vec![
            Span::raw(format!("{COLUMN_GAP}{NODE_LABEL}{COLUMN_GAP}")),
            Span::styled(OFF, theme.status_dim),
        ]),
        NodeLink::Missing | NodeLink::Unsupported => {
            Line::from(Span::styled(node.line(), theme.status_dim))
        }
    };
    vec![
        Line::from(Span::styled(NODE_SECTION, theme.keybind_key)),
        state,
    ]
}

fn hub_lines(hubs: &[LinkedHub], theme: &Theme) -> Vec<Line<'static>> {
    let mut lines = vec![Line::from(Span::styled(HUBS_SECTION, theme.keybind_key))];
    let labels: Vec<String> = hubs
        .iter()
        .map(|hub| escape_terminal_controls(&hub.label))
        .collect();
    let width = labels.iter().map(|label| label.width()).max().unwrap_or(0);
    for (hub, label) in hubs.iter().zip(labels) {
        let phase_style = match hub.phase {
            HubPhase::Connected => theme.tool_success,
            HubPhase::Failed(_) => theme.error,
            _ => theme.status_dim,
        };
        lines.push(Line::from(vec![
            Span::raw(format!("{COLUMN_GAP}{}", padded(&label, width))),
            Span::styled(hub.state(), phase_style),
            Span::styled(
                format!("{HUB_SEPARATOR}{}", client_count(hub.clients)),
                theme.status_dim,
            ),
        ]));
    }
    lines
}

fn policy_lines(status: &LinkStatus, theme: &Theme) -> Vec<Line<'static>> {
    let width = POLICY_LABELS
        .iter()
        .map(|label| label.width())
        .max()
        .unwrap_or(0);
    let roots: Vec<String> = status
        .roots
        .iter()
        .map(|root| escape_terminal_controls(&root.display().to_string()))
        .collect();
    let mut lines = Vec::new();
    match roots.split_first() {
        None => lines.push(policy_line(ROOTS, NONE.to_owned(), width, theme)),
        Some((first, rest)) => {
            lines.push(policy_line(ROOTS, first.clone(), width, theme));
            lines.extend(
                rest.iter()
                    .map(|root| policy_line("", root.clone(), width, theme)),
            );
        }
    }
    let services = if status.services.is_empty() {
        NONE.to_owned()
    } else {
        escape_terminal_controls(&status.services.join(LIST_SEPARATOR))
    };
    lines.push(policy_line(SERVICES, services, width, theme));
    lines.push(policy_line(
        PERMISSION_CAP,
        escape_terminal_controls(&status.permission_cap),
        width,
        theme,
    ));
    lines.push(policy_line(
        NEW_SESSIONS,
        if status.allow_new_sessions {
            ALLOWED
        } else {
            NOT_ALLOWED
        }
        .to_owned(),
        width,
        theme,
    ));
    lines
}

fn policy_line(label: &str, value: String, width: usize, theme: &Theme) -> Line<'static> {
    Line::from(vec![
        Span::styled(padded(label, width), theme.keybind_desc),
        Span::raw(value),
    ])
}

fn padded(text: &str, width: usize) -> String {
    let fill = width.saturating_sub(text.width());
    format!("{text}{}{COLUMN_GAP}", " ".repeat(fill))
}

fn content_width(area: Rect, width_percent: u16) -> u16 {
    let inner = Modal::inner_width(area.width, width_percent);
    inner.saturating_sub(horizontal_padding(inner).saturating_mul(2))
}

fn horizontal_padding(width: u16) -> u16 {
    if width >= H_PAD_STEP_WIDTH { H_PAD } else { 0 }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::PathBuf;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use test_case::test_case;

    use super::{
        ALLOWED, ClientsSeen, HUBS_SECTION, HubPhase, LinkCondition, LinkModal, LinkStatus,
        LinkedHub, NEW_SESSIONS, NO_NODE, NODE_UNSUPPORTED, NONE, NOT_ALLOWED, NodeLink,
        PERMISSION_CAP, PRIVATE_TAB, ROOTS, SERVICES, client_count,
    };

    const WIDTH: u16 = 180;
    const HEIGHT: u16 = 24;
    const BORDER: char = '│';
    const HUB: &str = "local server";
    const OTHER_HUB: &str = "office";
    const ROOT: &str = "/home/u/project";
    const OTHER_ROOT: &str = "/srv/shared";
    const FAILED: &str = "certificate expired";
    const CONNECTED: &str = "connected over Relay · QUIC";
    const PATH: &str = "Relay";
    const TRANSPORT: &str = "QUIC";
    const SERVICE_LIST: &str = "workbench, terminal";
    const CAP: &str = "auto";

    pub(crate) fn status() -> LinkStatus {
        LinkStatus {
            condition: LinkCondition::Connected,
            node: NodeLink::Missing,
            hubs: vec![
                LinkedHub {
                    label: HUB.to_owned(),
                    phase: HubPhase::Connected,
                    clients: 1,
                    path: Some(PATH),
                    transport: Some(TRANSPORT),
                },
                LinkedHub {
                    label: OTHER_HUB.to_owned(),
                    phase: HubPhase::Failed(FAILED.to_owned()),
                    clients: 0,
                    path: None,
                    transport: None,
                },
            ],
            roots: vec![PathBuf::from(ROOT), PathBuf::from(OTHER_ROOT)],
            services: SERVICE_LIST.split(", ").map(str::to_owned).collect(),
            permission_cap: CAP.to_owned(),
            allow_new_sessions: false,
            private: false,
            clients_seen: true,
        }
    }

    fn rows(status: &LinkStatus) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).unwrap();
        let mut modal = LinkModal::new();
        modal.open();
        terminal
            .draw(|frame| {
                modal.view(frame, frame.area(), Some(status));
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..HEIGHT)
            .map(|y| {
                (0..WIDTH)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .trim_end_matches(BORDER)
                    .trim_end()
                    .to_owned()
            })
            .collect()
    }

    fn row_with<'a>(rows: &'a [String], text: &str) -> &'a str {
        rows.iter()
            .find(|row| row.contains(text))
            .unwrap_or_else(|| panic!("no row shows {text}:\n{}", rows.join("\n")))
    }

    #[test_case(0, "0 clients"; "none")]
    #[test_case(1, "1 client"; "one")]
    #[test_case(2, "2 clients"; "several")]
    fn client_counts_agree_in_number(clients: usize, expected: &str) {
        assert_eq!(client_count(clients), expected);
    }

    #[test_case(LinkCondition::Off, false, "ADE · off"; "off")]
    #[test_case(LinkCondition::Paused, false, "ADE · paused"; "paused")]
    #[test_case(LinkCondition::Offline, false, "ADE · offline"; "offline")]
    #[test_case(LinkCondition::Connected, false, "ADE · 1 client"; "connected")]
    #[test_case(LinkCondition::Off, true, "ADE · private"; "private_over_off")]
    fn the_chip_names_the_state_a_private_tab_overrides(
        condition: LinkCondition,
        private: bool,
        expected: &str,
    ) {
        let status = LinkStatus {
            condition,
            private,
            ..status()
        };
        assert_eq!(status.label(), expected);
    }

    fn with_clients(clients: usize) -> LinkStatus {
        LinkStatus {
            condition: if clients > 0 {
                LinkCondition::Connected
            } else {
                LinkCondition::Offline
            },
            hubs: vec![LinkedHub {
                label: HUB.to_owned(),
                phase: HubPhase::Connected,
                clients,
                path: None,
                transport: None,
            }],
            clients_seen: false,
            ..status()
        }
    }

    #[test_case(&[0, 0], &[false, false]; "never_connected")]
    #[test_case(&[0, 1, 0, 0], &[false, true, true, true]; "stays_after_the_client_leaves")]
    #[test_case(&[2, 0], &[true, true]; "seen_from_the_first_status")]
    fn a_process_remembers_that_a_client_connected(clients: &[usize], seen: &[bool]) {
        let latch = ClientsSeen::default();
        let noted: Vec<bool> = clients
            .iter()
            .map(|&count| latch.note(with_clients(count)).clients_seen)
            .collect();
        assert_eq!(noted, seen);
    }

    #[test]
    fn the_modal_aligns_hubs_and_policy_in_columns() {
        let rows = rows(&status());
        let hub = row_with(&rows, HUB);
        let failed = row_with(&rows, OTHER_HUB);
        assert!(hub.ends_with(&format!("{CONNECTED} · 1 client")), "{hub}");
        assert!(
            failed.ends_with(&format!("{FAILED} · 0 clients")),
            "{failed}"
        );
        assert_eq!(hub.find(CONNECTED), failed.find(FAILED));
        let values = [
            row_with(&rows, ROOTS).find(ROOT),
            row_with(&rows, OTHER_ROOT).find(OTHER_ROOT),
            row_with(&rows, SERVICES).find(SERVICE_LIST),
            row_with(&rows, PERMISSION_CAP).find(CAP),
            row_with(&rows, NEW_SESSIONS).find(NOT_ALLOWED),
        ];
        assert!(
            values.iter().all(|column| *column == values[0]),
            "{rows:#?}"
        );
        row_with(&rows, "ADE · 1 client");
        assert!(!rows.iter().any(|row| row.contains(PRIVATE_TAB)));
    }

    /// The heading keeps the links' own state, so a private tab still learns
    /// that linking is off, and the line under it says why nothing reaches it.
    #[test]
    fn a_private_tab_shows_the_link_state_and_its_privacy() {
        let rows = rows(&LinkStatus {
            condition: LinkCondition::Off,
            private: true,
            ..status()
        });
        row_with(&rows, "ADE · off");
        row_with(&rows, PRIVATE_TAB);
    }

    #[test_case(NodeLink::Missing, NO_NODE; "no_node_says_to_start_one")]
    #[test_case(NodeLink::Unsupported, NODE_UNSUPPORTED; "windows_says_it_links_to_no_hub")]
    #[test_case(NodeLink::Connected { clients: 2 }, "caudra node  connected · 2 clients"; "a_linked_node_counts_its_clients")]
    #[test_case(NodeLink::Off, "caudra node  off"; "linking_off")]
    fn the_modal_shows_how_the_node_links(node: NodeLink, expected: &str) {
        let status = LinkStatus {
            node,
            hubs: Vec::new(),
            ..status()
        };

        let rows = rows(&status);

        row_with(&rows, expected);
        assert!(!rows.iter().any(|row| row.contains(HUBS_SECTION)));
        assert_eq!(status.summary(), status.node.line());
    }

    #[test]
    fn the_chip_counts_the_clients_the_node_carries() {
        let status = LinkStatus {
            node: NodeLink::Connected { clients: 2 },
            ..status()
        };

        assert_eq!(status.label(), "ADE · 3 clients");
    }

    #[test]
    fn no_roots_and_no_services_say_so() {
        let rows = rows(&LinkStatus {
            roots: Vec::new(),
            services: Vec::new(),
            allow_new_sessions: true,
            ..status()
        });
        assert!(row_with(&rows, ROOTS).ends_with(NONE));
        assert!(row_with(&rows, SERVICES).ends_with(NONE));
        let new_sessions = row_with(&rows, NEW_SESSIONS);
        assert!(new_sessions.ends_with(ALLOWED), "{new_sessions}");
        assert!(!new_sessions.contains(NOT_ALLOWED), "{new_sessions}");
    }

    #[test]
    fn the_tooltip_summarises_the_links_without_the_policy() {
        let summary = LinkStatus {
            private: true,
            ..status()
        }
        .summary();
        assert_eq!(
            summary,
            format!(
                "{NO_NODE}\n{HUB}: {CONNECTED}, 1 client\n{OTHER_HUB}: {FAILED}, 0 clients\n{PRIVATE_TAB}"
            )
        );
    }
}
