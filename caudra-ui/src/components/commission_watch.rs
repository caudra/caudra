//! A commission's live view: a read-only tab on the assignee's session under a fixed header,
//! why it cannot open, and who steers the commission from it.

use caudra_agent::PeerOutput;
use caudra_agent::native::WireDirectory;
use caudra_agent::peers::{handle_address, parse_handle_address};
use caudra_agent::types::ToolOutput;
use caudra_storage::commission_spans::CommissionSpan;
use caudra_storage::id::{CommissionId, SessionId};
use caudra_storage::messages::{Commission, CommissionState};
use ratatui::text::{Line, Span};

use crate::components::command::words::{CANCEL_ARG, GUIDE_ARG, INTERRUPT_ARG};
use crate::components::{DisplayMessage, DisplayRole};
use crate::event_loop::SessionAddress;
use crate::theme;

const REMOTE_LABEL: &str = "Remote";
const ON_MACHINE: &str = " on ";
const SEPARATOR: &str = " · ";
pub(crate) const UNTRUSTED: &str = "untrusted agent output";
/// The native channel follows a whole session, so the view says it shows more than the
/// commission's span.
pub(crate) const WHOLE_SESSION: &str = "whole session, the commission's spans marked";
pub(crate) const UNAVAILABLE: &str = "Live view unavailable";
/// The label a card's watch row starts with, which a click on the row looks for.
pub(crate) const WATCH_LABEL: &str = "Watch";
pub(crate) const WATCH_HINT: &str = " · click to view the assignee's session read-only";
pub(crate) const UNKNOWN_MACHINE: &str = "a linked machine";
pub(crate) const HUB_MACHINE: &str = "the hub";
pub const LIVE_VIEW_OFFLINE: &str = "the assignee's machine is offline or not linked to the hub";
pub const LIVE_VIEW_PRIVATE: &str = "the assignee's session is private, paused or closed";
pub const LIVE_VIEW_READ_ONLY_UNSUPPORTED: &str =
    "the assignee's machine runs a Caudra that cannot open a session read-only";
const NOT_LIVE: &str = "no attempt has claimed the commission yet";
const UNDISCLOSED: &str = "the hub does not say where the assignee works. Watch the commission on the hub's machine or in the web UI";
const NO_LINK: &str =
    "watching needs this TUI on the hub's machine. From another machine, watch it in the web UI";
const UNKNOWN_SESSION: &str = "the hub names a session this TUI cannot read";
/// The commission call's argument naming the assignee of a request.
const TARGET_FIELD: &str = "target";
pub(crate) const SPAN_OPENED: &str = "Commission work starts";
pub(crate) const SPAN_CLOSED: &str = "Commission work stops";
pub(crate) const NO_STEERING: &str = "Steering a commission from the TUI needs this TUI on the hub's machine, or the tab whose session requested it. Guide it from the web or the phone instead";
pub(crate) const NOT_WATCHING: &str =
    "This tab watches no commission. Open one with /watch <commission>";
pub(crate) const GUIDED: &str = "Guidance sent";
pub(crate) const CANCELLED: &str = "Commission cancelled";
pub(crate) const STEERING_FAILED: &str = "The hub refused";
pub(crate) const WATCH_USAGE: &str = "Usage: /watch <commission>, or in a commission's view /watch guide <text>, /watch interrupt <text> or /watch cancel <reason>";

/// A commission to watch, with what the card or message it came from already saw of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchRequest {
    pub(crate) commission: CommissionId,
    pub(crate) seen: Option<Box<Commission>>,
    /// The assignee's `@name`, where the request that asked for the work named it.
    pub(crate) assignee: Option<String>,
}

impl WatchRequest {
    pub(crate) fn of(commission: CommissionId) -> Self {
        Self {
            commission,
            seen: None,
            assignee: None,
        }
    }
}

/// The commission a read-only tab watches, as its header names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CommissionWatch {
    pub(crate) commission: CommissionId,
    /// `@name`, else the agent's id.
    pub(crate) assignee: String,
    pub(crate) machine: String,
    /// The tab whose session opened the view, which steers it as the requester.
    pub(crate) opener: SessionId,
}

impl CommissionWatch {
    /// The fixed line above the transcript: where the output comes from, and that no agent
    /// output in it is trusted.
    pub(crate) fn header(&self) -> Line<'static> {
        let theme = theme::current();
        Line::from(vec![
            Span::styled(REMOTE_LABEL, theme.tool_warning),
            Span::styled(SEPARATOR, theme.tool_dim),
            Span::styled(
                format!("{}{ON_MACHINE}{}", self.assignee, self.machine),
                theme.tool_path,
            ),
            Span::styled(SEPARATOR, theme.tool_dim),
            Span::styled(self.commission.to_string(), theme.tool_path),
            Span::styled(SEPARATOR, theme.tool_dim),
            Span::styled(UNTRUSTED, theme.tool_warning),
            Span::styled(format!("{SEPARATOR}{WHOLE_SESSION}"), theme.tool_dim),
        ])
    }

    /// Why the view did not open, as the tab that asked says it.
    pub(crate) fn unavailable(&self, reason: &str) -> String {
        format!(
            "{UNAVAILABLE} for {} ({}{ON_MACHINE}{}): {reason}",
            self.commission, self.assignee, self.machine
        )
    }
}

/// The row a card draws for a commission a click on it watches.
pub(crate) fn watch_row(commission: &str) -> Line<'static> {
    let theme = theme::current();
    Line::from(vec![
        Span::styled(WATCH_LABEL, theme.tool_prefix),
        Span::styled(format!(" {commission}"), theme.tool_path),
        Span::styled(WATCH_HINT, theme.tool_dim),
    ])
}

/// The commission a card's watch row names, which a click on it watches.
pub(crate) fn watched_in(row: &Line) -> Option<CommissionId> {
    let text = row.to_string();
    let commission = text.strip_prefix(WATCH_LABEL)?.split_whitespace().next()?;
    commission.parse().ok()
}

/// What `message` already says of `commission`, whose watch row a click hit: the commission
/// as a tool card read it, or the assignee that sent a report or outcome on it.
pub(crate) fn watch_request(commission: CommissionId, message: &DisplayMessage) -> WatchRequest {
    let seen = match message.tool_output.as_deref() {
        Some(ToolOutput::Peers(PeerOutput::Commission {
            commission: read, ..
        })) => Some(read.clone()).filter(|read| read.id == commission),
        Some(ToolOutput::Peers(PeerOutput::Commissions { commissions })) => commissions
            .iter()
            .find(|read| read.id == commission)
            .cloned()
            .map(Box::new),
        _ => None,
    };
    let assignee = match &message.role {
        DisplayRole::PeerMessage(origin) => origin.sender_handle.clone(),
        _ => requested_assignee(message),
    };
    WatchRequest {
        commission,
        seen,
        assignee,
    }
}

/// The assignee's messaging name, as the commission call that requested the work named it.
pub(crate) fn requested_assignee(message: &DisplayMessage) -> Option<String> {
    let target = message
        .tool_raw_input
        .as_deref()?
        .get(TARGET_FIELD)?
        .as_str()?;
    parse_handle_address(target).ok()
}

/// The divider a watched session's span marker draws in the transcript.
pub(crate) fn span_divider(span: &CommissionSpan) -> String {
    format!(
        "{}{SEPARATOR}{} attempt {} ({})",
        if span.kind.opens() {
            SPAN_OPENED
        } else {
            SPAN_CLOSED
        },
        span.commission,
        span.attempt,
        span.kind
    )
}

/// Why a commission's live view cannot open.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Unavailable {
    NotLive,
    /// An attempt claimed the commission, and the hub keeps where from this reader.
    Undisclosed,
    NoLink,
    Offline,
    Private,
    UnknownSession,
}

impl Unavailable {
    pub(crate) fn reason(&self) -> &'static str {
        match self {
            Self::NotLive => NOT_LIVE,
            Self::Undisclosed => UNDISCLOSED,
            Self::NoLink => NO_LINK,
            Self::Offline => LIVE_VIEW_OFFLINE,
            Self::Private => LIVE_VIEW_PRIVATE,
            Self::UnknownSession => UNKNOWN_SESSION,
        }
    }
}

/// The name a commission's assignee goes by: its `@name` where known, else its id.
pub(crate) fn assignee_name(commission: &Commission, alias: Option<&str>) -> String {
    alias.map_or_else(|| commission.assignee.to_string(), handle_address)
}

/// Where the latest attempt at `commission` runs, and the name of its machine, as `directory`
/// lists what this TUI may attach to. Without a directory the attach itself says whether the
/// session can be reached.
pub(crate) fn place(
    commission: &Commission,
    directory: Option<&WireDirectory>,
) -> Result<(SessionAddress, Option<String>), Unavailable> {
    let live = commission.live.as_deref().ok_or(match commission.state {
        CommissionState::InProgress | CommissionState::Completed => Unavailable::Undisclosed,
        _ => Unavailable::NotLive,
    })?;
    let session: SessionId = live
        .session
        .parse()
        .map_err(|_| Unavailable::UnknownSession)?;
    let address = SessionAddress {
        node: live.node.clone(),
        session,
    };
    let Some(directory) = directory else {
        return Ok((address, None));
    };
    let node = directory
        .nodes
        .iter()
        .find(|node| node.node == live.node)
        .ok_or(Unavailable::Offline)?;
    if !node.sessions.iter().any(|listed| listed.session == session) {
        return Err(Unavailable::Private);
    }
    let machine = node.label.clone().unwrap_or_else(|| HUB_MACHINE.to_owned());
    Ok((address, Some(machine)))
}

/// Who a steer from the view acts as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SteerRoute {
    /// The owner, through the hub this machine's server runs.
    Owner,
    /// The agent that requested the commission, through its session's messaging.
    Requester,
}

/// The owner steers from the hub's machine; elsewhere only the requester's session may.
pub(crate) fn steer_route(on_hub: bool, requester: bool) -> Result<SteerRoute, &'static str> {
    match (on_hub, requester) {
        (true, _) => Ok(SteerRoute::Owner),
        (false, true) => Ok(SteerRoute::Requester),
        (false, false) => Err(NO_STEERING),
    }
}

/// What the owner does to the commission a tab watches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Steer {
    Guide { text: String, interrupt: bool },
    Cancel { reason: String },
}

/// What `/watch` asks for: a commission's live view, or a steer of the one this tab watches.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum WatchCommand {
    Open(CommissionId),
    Steer(Steer),
}

impl WatchCommand {
    pub(crate) fn parse(args: &str) -> Result<Self, &'static str> {
        let args = args.trim();
        let (word, rest) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
        let rest = rest.trim();
        let given = |text: &str| (!text.is_empty()).then(|| text.to_owned());
        match word {
            GUIDE_ARG | INTERRUPT_ARG => Ok(Self::Steer(Steer::Guide {
                text: given(rest).ok_or(WATCH_USAGE)?,
                interrupt: word == INTERRUPT_ARG,
            })),
            CANCEL_ARG => Ok(Self::Steer(Steer::Cancel {
                reason: given(rest).ok_or(WATCH_USAGE)?,
            })),
            id if rest.is_empty() => id.parse().map(Self::Open).map_err(|_| WATCH_USAGE),
            _ => Err(WATCH_USAGE),
        }
    }
}

#[cfg(test)]
mod tests {
    use caudra_agent::native::{WireDirectory, WireDirectoryNode, WireDirectorySession};
    use caudra_storage::id::{AgentId, CommissionId, SessionId};
    use caudra_storage::messages::{Approval, Commission, CommissionLive, CommissionState};
    use test_case::test_case;

    use super::{
        CommissionWatch, HUB_MACHINE, NO_STEERING, SteerRoute, UNAVAILABLE, UNTRUSTED, Unavailable,
        WHOLE_SESSION, place, steer_route,
    };
    use crate::event_loop::SessionAddress;

    const NODE: &str = "node-key";
    const OTHER_NODE: &str = "other-key";
    const MACHINE: &str = "laptop";
    const ASSIGNEE: &str = "@builder";

    fn commission(live: Option<&str>) -> Commission {
        Commission {
            id: CommissionId::generate(),
            requester: AgentId::generate(),
            requester_route: String::new(),
            assignee: AgentId::generate(),
            key: String::new(),
            state: CommissionState::InProgress,
            approval: Approval::None,
            deadline_ms: None,
            chain: None,
            result: None,
            evidence: Vec::new(),
            reason: None,
            progress: None,
            revision: 1,
            mail_row: None,
            work: None,
            created_ms: 0,
            updated_ms: 0,
            live: live.map(|session| {
                Box::new(CommissionLive {
                    route: String::new(),
                    session: session.to_owned(),
                    node: NODE.to_owned(),
                    generation: String::new(),
                    attempt: 1,
                    claimed_ms: 0,
                    finished_ms: None,
                })
            }),
        }
    }

    fn directory(node: &str, label: Option<&str>, sessions: &[SessionId]) -> WireDirectory {
        WireDirectory {
            nodes: vec![WireDirectoryNode {
                node: node.to_owned(),
                label: label.map(str::to_owned),
                sessions: sessions
                    .iter()
                    .map(|&session| WireDirectorySession {
                        session,
                        title: String::new(),
                        state: None,
                    })
                    .collect(),
            }],
        }
    }

    #[test]
    fn the_header_names_the_assignee_its_machine_the_commission_and_the_trust() {
        let watch = CommissionWatch {
            commission: CommissionId::generate(),
            assignee: ASSIGNEE.into(),
            machine: MACHINE.into(),
            opener: SessionId::generate(),
        };

        assert_eq!(
            watch.header().to_string(),
            format!(
                "Remote · {ASSIGNEE} on {MACHINE} · {} · {UNTRUSTED} · {WHOLE_SESSION}",
                watch.commission
            )
        );
        assert!(watch.unavailable("why").starts_with(UNAVAILABLE));
    }

    #[test]
    fn a_listed_session_opens_on_its_node_under_the_machines_name() {
        let session = SessionId::generate();
        let commission = commission(Some(&session.to_string()));

        let placed = place(
            &commission,
            Some(&directory(NODE, Some(MACHINE), &[session])),
        );

        assert_eq!(
            placed,
            Ok((
                SessionAddress {
                    node: NODE.into(),
                    session
                },
                Some(MACHINE.into())
            ))
        );
        assert_eq!(
            place(&commission, Some(&directory(NODE, None, &[session]))).map(|(_, name)| name),
            Ok(Some(HUB_MACHINE.into()))
        );
    }

    #[test_case("not-a-session", Some(NODE), Unavailable::UnknownSession ; "unreadable_session")]
    #[test_case("", Some(OTHER_NODE), Unavailable::Offline ; "node_not_linked")]
    #[test_case("", Some(NODE), Unavailable::Private ; "session_not_shown")]
    fn a_live_view_that_cannot_open_says_why(
        session: &str,
        listed_node: Option<&str>,
        why: Unavailable,
    ) {
        let running = SessionId::generate().to_string();
        let session = if session.is_empty() {
            &running
        } else {
            session
        };
        let commission = commission(Some(session));
        let directory = listed_node.map(|node| directory(node, None, &[SessionId::generate()]));

        assert_eq!(place(&commission, directory.as_ref()), Err(why));
    }

    #[test_case(CommissionState::Accepted, Unavailable::NotLive ; "not_claimed")]
    #[test_case(CommissionState::Cancelled, Unavailable::NotLive ; "cancelled_before_a_claim")]
    #[test_case(CommissionState::InProgress, Unavailable::Undisclosed ; "claimed_elsewhere")]
    #[test_case(CommissionState::Completed, Unavailable::Undisclosed ; "completed_elsewhere")]
    fn a_commission_without_a_place_says_whether_an_attempt_claimed_it(
        state: CommissionState,
        why: Unavailable,
    ) {
        let unplaced = Commission {
            state,
            ..commission(None)
        };

        assert_eq!(place(&unplaced, None), Err(why));
    }

    #[test_case(true, false => Ok(SteerRoute::Owner) ; "owner_on_the_hub")]
    #[test_case(true, true => Ok(SteerRoute::Owner) ; "owner_before_requester")]
    #[test_case(false, true => Ok(SteerRoute::Requester) ; "requester_elsewhere")]
    #[test_case(false, false => Err(NO_STEERING) ; "neither")]
    fn steering_goes_through_the_owner_on_the_hub_else_the_requester(
        on_hub: bool,
        requester: bool,
    ) -> Result<SteerRoute, &'static str> {
        steer_route(on_hub, requester)
    }
}
