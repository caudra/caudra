//! `caudra serve`: one Caudra web server per user, on a tokio runtime of its
//! own beside the smol agent side.

#[cfg(all(test, caudra_dev_dylib))]
extern crate dev_dylib;

mod access;
mod acp_socket;
mod addresses;
pub mod agents;
mod app_triggers;
mod apps;
#[cfg(feature = "web-ui")]
mod assets;
mod auth;
mod browser;
mod client;
pub mod commissions;
mod compression;
#[cfg(caudra_computers)]
mod computer_reach;
#[cfg_attr(not(caudra_computers), path = "computers/unavailable.rs")]
mod computers;
mod connect;
mod console;
mod detect_language;
mod device_proof;
mod device_routes;
mod device_sessions;
mod devices;
mod docs;
mod events;
mod grouped;
mod holder;
mod http3;
mod hub_name;
mod inbox;
mod incognito;
mod instance;
mod integrations;
mod interfaces;
mod lifetime;
mod link;
mod mail_ingress;
pub mod mail_stream;
pub mod mail_tokens;
mod manage;
mod media;
mod memory_admin;
mod messaging;
mod node;
mod node_instance;
mod notification_policy;
mod pairing;
#[cfg(not(feature = "web-ui"))]
mod placeholder;
mod plain_text;
mod precondition;
mod projects;
mod push;
mod qr;
pub use qr::pairing_qr;
mod remote_images;
mod remote_media;
mod removals;
mod restart;
mod roots;
mod route;
mod routes;
mod session_hosts;
mod sessions;
mod setup;
#[cfg(test)]
mod slow_link;
mod spaces;
pub mod stamp;
mod take_over;
mod terminal;
#[cfg(test)]
mod test_logs;
#[cfg(test)]
mod test_server;
mod websocket;
mod workbench;

use std::fmt::{self, Display};
#[cfg(unix)]
use std::future;
use std::io;
#[cfg(unix)]
use std::mem::MaybeUninit;
use std::net::{self, IpAddr, SocketAddr};
#[cfg(unix)]
use std::os::unix::net::UnixListener as StdUnixListener;
#[cfg(windows)]
use std::os::windows::io::AsRawSocket;
use std::panic;
use std::path::PathBuf;
use std::pin::{Pin, pin};
use std::process;
#[cfg(unix)]
use std::ptr;
#[cfg(test)]
use std::sync::Weak;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use axum::Router;
use axum::serve::{Listener, ListenerExt, TapIo};
use caudra_agent::apps::release as release_apps;
#[cfg(test)]
use caudra_agent::library::LibraryRoots;
use caudra_agent::peers::PeerHost;
use caudra_agent::session::persist::SessionWriter;
#[cfg(all(test, caudra_computers))]
use caudra_agent::tools::native::computer::ComputerReach;
use caudra_config::{ComputersConfig, ConnectConfig, MessagingConfig, PushConfig};
use caudra_docs::DocsLibrary;
use caudra_integrations::Hub;
use caudra_integrations::connection::Http;
use caudra_integrations::transport::Transport;
use caudra_link::control::ProcessKind;
use caudra_storage::private_file::PrivateFileError;
#[cfg(caudra_computers)]
use caudra_storage::sessions::process_started;
use caudra_storage::{StateDir, StorageError};
pub use client::Client as ServeClient;
use http::StatusCode;
use hyper::server::conn::http1;
use hyper::service::Service;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto::Builder as AutoBuilder;
use hyper_util::service::TowerToHyperService;
use jiff::Timestamp;
use mail_ingress::MailIngress;
#[cfg(unix)]
use rustix::process::geteuid;
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::{TcpListener, TcpStream};
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};
use tokio::runtime::{Builder, Handle, Runtime};
#[cfg(unix)]
use tokio::signal::unix::{Signal, SignalKind, signal};
#[cfg(windows)]
use tokio::signal::windows::{CtrlC, CtrlClose, ctrl_c, ctrl_close};
use tokio::sync::Semaphore;
use tokio::time;
use tokio_util::sync::CancellationToken;
use url::{Host, Url};
#[cfg(windows)]
use windows_sys::Win32::Networking::WinSock::{SO_EXCLUSIVEADDRUSE, SOL_SOCKET, setsockopt};

use acp_socket::{SOCKET_LIMITS, SocketLimits, Sockets};
use app_triggers::{Commissioner, Triggers};
use apps::AppFrames;
#[cfg(feature = "web-ui")]
use assets::{print_assets, web_ui_build};
use auth::{Auth, Hosts, Principal, Secret};
#[cfg(caudra_computers)]
use computers::{
    ComputerService,
    transfers::{Transfers, settle, sync},
};
use connect::Connect;
use device_proof::{KeyAge, PairingKey, PairingUnavailable};
use device_sessions::DeviceSessions;
use devices::Devices;
use events::EventHub;
use holder::{PortHolder, by_holder, port_holder};
use hub_name::HubName;
use instance::{SERVE_DIRECTORY, ServerUrl};
use interfaces::{PairInterface, is_tailscale, pair_interfaces};
use lifetime::Lifetime;
#[cfg(test)]
use link::NodeDeadlines;
use link::{HostedSessions, LinkHub, VaultQuota, install_hub_side, node_deadlines};
use manage::mcp::McpSignIns;
#[cfg(test)]
use manage::provider_accounts::PoolSource;
use manage::provider_accounts::{self, ProviderAccountPools};
use manage::{library, settings};
use node::{LocalNode, Node, NodeState, Nodes, SELF_FRAME_PREFIX};
#[cfg(not(feature = "web-ui"))]
use placeholder::{print_assets, web_ui_build};
use projects::{Changing, WORKTREE_LIFETIME};
use push::{AppNotices, Live, LiveNotifier, Notifier, Timing};
use route::{DirectVia, RoutePath};
use routes::{AppState, ServerInfo};
use take_over::{Releaser, TakeOvers};

pub use acp_socket::{AcpConnector, AcpInput, AcpOutput, AcpStopError, NativeJoin, NativeServing};
pub use auth::{LOCALHOST, LOGIN_CODE_LIFETIME, LOGIN_FRAGMENT, PairingId, PairingState};
#[cfg(unix)]
pub use browser::serve_holder_browser;
pub use browser::{
    BrowserProfileError, CookieProfile, PROFILES_NEED_SERVE, browser_profiles, browser_reach,
    create_browser_profile, delete_browser_profile, import_browser_cookies,
    preview_browser_cookies, running_browsers, set_browser_profile_extensions,
    set_browser_profile_filter_lists, stop_browser, use_browser_profile,
};
pub use caudra_link::{CloseCode, LinkError};
#[cfg(caudra_computers)]
pub use computer_reach::{computer_reach, linked_machine};
#[cfg(not(caudra_computers))]
pub use computers::reach::computer_reach;
#[cfg(all(caudra_computers, debug_assertions))]
pub use computers::{desktop_clipboard, desktop_element_call};
#[cfg(debug_assertions)]
pub use connect::{CA_FILE_VAR, RELAY_ADDRESS_VAR, RELAY_UDP_ADDRESS_VAR};
pub use connect::{
    CONNECT_INTERFACE, ConnectPreview, RelayNetwork, STALE_CONNECT, connect_disable,
    connect_enable, connect_forget, connect_location_change, connect_rotate,
    connect_rotation_preview, connect_status,
};
pub use console::{
    Look, PLAIN_HTTP, ReadyScreen, Starting, colour, erase, pair_block, print_line, print_warning,
    show_starting,
};
pub use events::{Activity, MAX_LISTED_SUBAGENTS, StatusFeed, listed_stall};
pub use incognito::IncognitoTurn;
pub use instance::{Claim, HTTP_SCHEME, Instance, RECORD_FILE, Running, ServeRecord};
#[cfg(unix)]
pub use instance::{SOCKET_DIRECTORY, SOCKET_FILE};
pub use interfaces::{PairChoice, find_interface};
#[cfg(target_os = "linux")]
pub use link::{AskError, ComputerAsk, ask_from_computer, managed_computer_node};
pub use link::{
    AttachError, CollectionsError, HeadlessNode, LimitDefaults, LimitsChange, LinkPath, LinkPhase,
    LinkStore, LinkTransport, LinkWatch, LinkedControl, LinkedHubStatus, LinkedProcess,
    LiveNodePolicy, MAIL_OFF, MailHubError, MailLink, NO_HUB_LINE, NO_NODES_LINE,
    NO_PAIRED_HUB_LINE, NO_SUCH_TOKEN, NODE_PAIR_LINE, NODE_READY_LINE, NOT_A_SUBSCRIBE_TOKEN,
    NOT_ON_HUB, NOT_THE_HUB, NodeControls, NodeError, NodeLabel, NodeParts, NodePolicy,
    PolicySnapshot, ProcessLinkStatus, SHELL_HISTORY_LINE, change_limits, change_mail_token,
    collection_lines, create_mail_subscription, create_mail_token, follow_provider_account_renames,
    grant_node, has_linked_machine, hub_lines, hub_reach, hub_status, install_hub_choices,
    invite_node, limit_lines, linked_labels, mail_command, mail_subscriptions, mail_tokens,
    manage_hub, node_lines, own_node_id, pair_hub, pair_unless_paired, pause_mail, remove_hub,
    remove_mail_subscription, remove_node, reset_key, reset_key_preview, revoke_mail_token,
    revoke_node, services_in_force,
};
#[cfg(caudra_computers)]
pub use link::{
    HubFirewallReview, HubFirewallSaid, HubProfileEdit, HubRules, NO_HUB_PROFILES_LINE,
    assign_hub_firewall, create_hub_firewall, edit_hub_firewall, hub_firewall_lines,
    hub_firewall_profile_lines, import_hub_firewall, remove_hub_firewall, review_hub_firewall,
};
#[cfg(unix)]
pub use node_instance::{NODE_RECORD_FILE, NodeRecord, read_node_record, restart_node};
pub use node_instance::{NodeClaim, stop_node};
pub use pairing::settled_pairing;
pub use projects::Projects;
pub use push::MobileSession;
pub use removals::{Holders, HostClaim, IdleClose};
pub use restart::{BinaryCheck, Restarts};
pub use roots::Roots;
pub use routes::{LOGIN_CODE_FIELD, LOGIN_PATH};
pub use session_hosts::{
    HostAction, HostRequest, HostResult, HostResults, HostState, SessionHost, SessionHosts,
};
pub use sessions::{HostSessions, SessionVisibility};
pub use take_over::move_to_server;
#[cfg(unix)]
pub use terminal::TerminalHolders;

/// "CAUDR" on a phone keypad. Unassigned at IANA and below the ephemeral
/// ranges of Linux (32768 and up), macOS and Windows (49152 and up), so an
/// outgoing connection never takes it first.
const DEFAULT_PORT: u16 = 22837;
const DEBUG_PORT: u16 = 22838;
/// Debug builds keep a state directory of their own and a port of their own,
/// so a development server runs beside an installed one.
pub const BUILD_PORT: u16 = if cfg!(debug_assertions) {
    DEBUG_PORT
} else {
    DEFAULT_PORT
};
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The line a started server prints before its login link. Scripts wait for it.
pub const READY_LINE: &str = "Caudra server ready";
pub const RUNNING_LINE: &str = "Caudra server already running";
pub const STOPPED_LINE: &str = "Caudra server stopped";
pub const SIGNED_IN_LINE: &str = "A browser signed in";
/// What `caudra serve pair` prints before a link for each address.
pub const PAIR_LINE: &str = "Open one of these links on the other device. A link signs in one device, once, within 5 minutes:";
/// What `caudra serve pair` prints on a terminal before the link it shows.
pub const PAIR_SCREEN_LINE: &str = "Scan this code with the other device, or open the link there. The link signs in one device, once, within 5 minutes:";
pub const PAIR_PROMPT: &str =
    "Type a number to show another interface's code, or press Enter to quit: ";
/// What a started server prints under the links for other devices.
pub const PAIR_HINT: &str = "Run caudra serve pair for another interface's QR code, or for a new link once a device used one of these.";
const SHOWN_MARKER: char = '*';
const NO_INTERFACE: &str = "No interface has the name or address ";
const CHOOSE_INTERFACE: &str = "Choose one of: ";
pub const NO_SERVER_LINE: &str = "No Caudra server runs. Start one that other devices can reach, such as caudra serve --bind 0.0.0.0, then run caudra serve pair again.";
pub const LOOPBACK_ONLY: &str =
    "The Caudra server listens on loopback only, so no other device can reach it.";
pub const NO_REACHABLE_ADDRESS: &str = "The Caudra server has no address another device can reach.";
pub const REBIND_ADVICE: &str = "Restart it on an address other devices reach: caudra serve --replace --bind 0.0.0.0 for every address, or --bind with one address, such as a Tailscale one.";
const PID_LINE_PREFIX: &str = "PID ";
const WARNING: &str = "Warning: ";
const NEW_PAIRING_KEY: &str = "This server made a new pairing key. Phones that learned its previous key take it for another server until they pair again.";
const THREAD_NAME: &str = "caudra-serve";
/// Where a stop or restart that the server's own terminal asked for came from.
const TERMINAL_SOURCE: &str = "terminal";
const STOP_THREAD_NAME: &str = "caudra-serve-stop";
const STOP_PANICKED: &str = "the sessions' stop panicked";
const WORKER_THREADS: usize = 2;
pub(crate) const CONNECT_HEADER_TIMEOUT: Duration = Duration::from_secs(10);
/// Streams one HTTP/2 connection carries at once: a tab's sockets and the
/// requests it sends at the same time, many times over.
pub(crate) const MAX_H2_STREAMS: u32 = 128;
/// The decoded headers of one HTTP/2 request. Requests carry a bearer token
/// and no cookie, so this is far above what a browser sends, and far below
/// hyper's default of 16 MiB.
pub(crate) const MAX_H2_HEADER_LIST_BYTES: u32 = caudra_h3::MAX_FIELD_SECTION as u32;
/// hyper's own defaults against streams opened and reset in a flood (CVE-2023-44487)
/// and against a peer that makes the server reset streams, set here so they
/// stay on.
const MAX_PENDING_ACCEPT_RESET_STREAMS: usize = 20;
const MAX_LOCAL_ERROR_RESET_STREAMS: usize = 1024;
/// An idle HTTP/2 connection pings its peer this often, and drops it once a
/// ping goes unanswered this long.
const H2_PING_INTERVAL: Duration = Duration::from_secs(60);
const H2_PING_TIMEOUT: Duration = Duration::from_secs(20);
/// How long open connections and sockets may finish once a stop is
/// requested, or once they reach their lifetime. Whatever is still open after
/// it is dropped, so a stop always ends.
pub(crate) const DRAIN_BUDGET: Duration = Duration::from_secs(1);
/// How long the blocking work still running on the server's runtime once it
/// drained and its worktree changes ended may take to finish: a status poll
/// that waits on the terminals or on the sessions, or a session listing.
/// Work still running after it is left to the process's exit, and the stop
/// counts as unclean. The sessions' own stop deadline starts after it.
const RUNTIME_STOP_BUDGET: Duration = Duration::from_secs(3);
/// How long a stop waits for the worktree changes still running before it
/// says it does.
const CHANGES_NOTICED_AFTER: Duration = Duration::from_secs(1);
/// How long the git of the worktree changes a stop cut short has to end once
/// killed, so none runs on once the lock is let go.
const GIT_KILLED_WITHIN: Duration = Duration::from_secs(2);
const FINISHING_CHANGES_LINE: &str = "Finishing a worktree change before the server stops; this can take a few minutes. Press Ctrl-C again to stop now and leave it unfinished";
/// Every request a client of this server makes takes milliseconds, so a
/// connection that is still open after this long is winding down: one that
/// sends its head or body a byte at a time, never sends them, or never reads
/// what it was sent. Its slot frees within this and the drain budget. A
/// connection upgraded to a socket leaves its slot and this lifetime behind
/// once the upgrade is answered, and lives by the socket's own pings. One
/// creating or removing a worktree, which runs git over a whole tree, holds
/// its connection until it answers, one that signs a device in or out until
/// the device list is written, and one that carries an event stream
/// until the stream ends.
const CONNECTION_LIFETIME: Duration = Duration::from_secs(10);
/// Far below a default descriptor limit of 1024, so the process never runs
/// out of descriptors and stops accepting altogether.
const MAX_CONNECTIONS: u32 = 256;
/// What tokio's own listeners queue: room for a burst while every slot is
/// taken.
const LISTEN_BACKLOG: i32 = 1024;
/// How the sign-in line names a browser that came over the control socket.
#[cfg(unix)]
const CONTROL_PEER: &str = "this machine's control socket";
#[cfg(caudra_computers)]
const PEER_NOT_TIMED: &str = "could not read when the process on the control socket started";
pub(crate) const SERVE_LIMITS: Limits = Limits {
    lifetime: CONNECTION_LIFETIME,
    connections: MAX_CONNECTIONS,
};
/// Only this user's command line connects to the socket, one request at a
/// time, so a few slots leave room for scripts.
#[cfg(unix)]
const CONTROL_CONNECTIONS: u32 = 8;
#[cfg(unix)]
const CONTROL_LIMITS: Limits = Limits {
    lifetime: CONNECTION_LIFETIME,
    connections: CONTROL_CONNECTIONS,
};
#[cfg(unix)]
const SIGINT: &str = "SIGINT";
#[cfg(unix)]
const SIGTERM: &str = "SIGTERM";
#[cfg(unix)]
const SIGHUP: &str = "SIGHUP";
#[cfg(windows)]
const CTRL_C: &str = "Ctrl+C";
#[cfg(windows)]
const CTRL_CLOSE: &str = "console closed";

type WebListener = TapIo<TcpListener, fn(&mut TcpStream)>;

#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    #[error(
        "{addr} is already in use{}; pass --port <PORT> for another port, or --port 0 for any free one",
        by_holder(.holder)
    )]
    PortInUse {
        addr: SocketAddr,
        holder: Option<PortHolder>,
    },
    #[error("listen on {addr}: {source}")]
    Bind { addr: SocketAddr, source: io::Error },
    #[error("control socket {}: {source}", .path.display())]
    BindSocket { path: PathBuf, source: io::Error },
    #[error("no secure random source: {0}")]
    Random(getrandom::Error),
    #[error("serve record {}: {source}", .path.display())]
    Record {
        path: PathBuf,
        source: serde_json::Error,
    },
    #[error(
        "another caudra serve holds this state directory but published no address in {path} within {budget:?}"
    )]
    Unpublished { path: PathBuf, budget: Duration },
    #[error("the Caudra server (PID {pid}) was asked to stop but still runs after {budget:?}")]
    StillServing { pid: u32, budget: Duration },
    #[error(
        "the Caudra server (PID {pid}) stopped to restart but did not answer again within {budget:?}; check its terminal or log, or start it with caudra serve"
    )]
    NotBack { pid: u32, budget: Duration },
    #[error("the Caudra server (PID {pid}) did not answer: {source}")]
    Unreachable { pid: u32, source: io::Error },
    /// `said` is the body of the answer, empty when it had none.
    #[error("the Caudra server (PID {pid}) answered {status}")]
    Refused {
        pid: u32,
        status: StatusCode,
        said: String,
    },
    #[error(
        "serve.json names {addr} for the Caudra server (PID {pid}), which is no longer an address of this machine, so the server secret is not sent there; end that process and start the server again"
    )]
    NotThisMachine { pid: u32, addr: SocketAddr },
    #[error("serve.json names PID {recorded}, but the server that answered is PID {answered}")]
    Impostor { recorded: u32, answered: u32 },
    #[error(
        "the Caudra server (PID {pid}) answered with something other than a login code: {source}"
    )]
    Reply { pid: u32, source: serde_json::Error },
    #[error(
        "{} is served by user {uid}, not by you, so the server secret is not sent there",
        .path.display()
    )]
    NotYours { path: PathBuf, uid: u32 },
    #[error(
        "{} holds a server secret but belongs to user {uid}, so it is not trusted; remove it: rm {}",
        .path.display(),
        .path.display()
    )]
    RecordNotYours { path: PathBuf, uid: u32 },
    #[error(
        "{} holds the server secret but other users may read or write it (mode {mode:o}); run: chmod 600 {}",
        .path.display(),
        .path.display()
    )]
    RecordNotPrivate { path: PathBuf, mode: u32 },
    #[error("{} is not a regular file, so it is not a serve record", .path.display())]
    RecordNotFile { path: PathBuf },
    #[error(
        "the state directory {} belongs to user {uid}, so Caudra keeps no secret or socket there; set XDG_STATE_HOME to a directory of your own",
        .path.display()
    )]
    StateDirNotYours { path: PathBuf, uid: u32 },
    #[error(
        "other users may write to the state directory {} (mode {mode:o}), so Caudra keeps no secret or socket there; run: chmod go-w {}",
        .path.display(),
        .path.display()
    )]
    StateDirNotPrivate { path: PathBuf, mode: u32 },
    #[error(
        "{} is in the way of the server's socket and is not one caudra serve made for you, so it is left in place; remove it and run caudra serve again",
        .path.display()
    )]
    SocketInTheWay { path: PathBuf },
    #[error(
        "the server's socket would be {}, which is {} bytes long, and this system takes at most {max}; set XDG_STATE_HOME to a shorter directory",
        .path.display(),
        .path.as_os_str().len()
    )]
    SocketPathTooLong { path: PathBuf, max: usize },
    #[error(
        "{} is a link, or not a regular file of yours, so it is not read as the list of signed-in browsers; remove it and run caudra serve again",
        .path.display()
    )]
    DevicesInTheWay { path: PathBuf },
    #[error(
        "{} lists the signed-in browsers but other users may read or write it (mode {mode:o}); run: chmod 600 {}",
        .path.display(),
        .path.display()
    )]
    DevicesNotPrivate { path: PathBuf, mode: u32 },
    #[error("the ACP sessions did not stop cleanly: {0}")]
    AcpStop(AcpStopError),
    #[error("the ACP sessions did not stop within {deadline:?}")]
    AcpStopTimedOut { deadline: Duration },
    #[error(
        "the server's own work, such as asking the terminals what their sessions do or listing sessions, did not finish within {budget:?}"
    )]
    WorkStillRunning { budget: Duration },
    #[error("a worktree change, or the git it ran, was still running when the server stopped")]
    ChangesUnfinished,
    #[error(
        "no node with id {id} is paired with this server; list them with: caudra serve nodes list"
    )]
    NoSuchNode { id: String },
    #[error(
        "node {id} is revoked, which removing never undoes. Pair the machine as a new node instead"
    )]
    RevokedNode { id: String },
    #[error("{name} is not a scope. The scopes are {known}")]
    UnknownScope { name: String, known: String },
    #[error("the hub keeps no firewall profile {id}; list them with: caudra serve firewall list")]
    NoSuchHubFirewallProfile { id: String },
    #[error(
        "{node} has no firewall profile of its own named {name}. Its profiles show in: caudra computer firewall list, with --node for a linked machine"
    )]
    NoSuchMachineFirewallProfile { node: String, name: String },
    #[error(
        "the hub already keeps firewall profile {id} named {name}. Give the moved profile another name with --name NEW"
    )]
    HubFirewallNameTaken { name: String, id: String },
    #[error(
        "{reason} Name a linked machine by its label or node ID from caudra serve nodes list, or self for the hub's own machine"
    )]
    UnknownMachine { reason: String },
    /// The hub refused a change to its firewall profiles, for the reason it answered.
    #[error("{reason}")]
    HubFirewallRefused { reason: String },
    /// The running server links no process, for the reason it answered.
    #[error("{reason}")]
    LinkingUnavailable { reason: String },
    /// The server's `caudra connect` did nothing, for the reason it answered.
    #[error("{reason}")]
    ConnectRefused { reason: String },
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("the hub's name: {0}")]
    HubName(#[from] PrivateFileError),
}

/// Whether sessions may still run once a server stopped as `stopped` says.
/// Every failed stop may have left some, so the serve lock, and every other
/// sign that this Caudra runs, stays until the process exits.
pub fn sessions_may_run(stopped: &Result<(), ServeError>) -> bool {
    stopped.is_err()
}

/// The line after the login link of a running server, naming its process.
pub fn pid_line(pid: u32) -> String {
    format!("{PID_LINE_PREFIX}{pid}")
}

/// What `caudra serve pair` prints when its output is no terminal, and a
/// started server after its own link: [`PAIR_LINE`], then each link as
/// `<interface>: <url>`.
pub fn pair_lines(links: &[PairChoice]) -> String {
    let mut lines = PAIR_LINE.to_owned();
    for link in links {
        lines.push_str(&format!("\n{}: {}", link.interface, link.url));
    }
    lines
}

/// What `caudra serve pair` shows on a terminal: [`PAIR_SCREEN_LINE`],
/// `links[shown]` with its QR code, and with `choices`, the numbered list
/// of every link's interface, the shown one marked, then [`PAIR_PROMPT`].
pub fn pair_screen(links: &[PairChoice], shown: usize, choices: bool) -> String {
    let link = &links[shown];
    let mut lines = format!(
        "{PAIR_SCREEN_LINE}\n{} ({}): {}",
        link.interface,
        link.host(),
        link.url
    );
    if let Some(code) = qr::terminal(&link.url) {
        lines.push_str(&format!("\n{code}"));
    }
    if !choices {
        return lines;
    }
    let width = links
        .iter()
        .map(|link| link.interface.chars().count())
        .max()
        .unwrap_or_default();
    for (index, link) in links.iter().enumerate() {
        let marker = if index == shown { SHOWN_MARKER } else { ' ' };
        lines.push_str(&format!(
            "\n{marker} {}) {:<width$}  {}",
            index + 1,
            link.interface,
            link.host()
        ));
    }
    lines.push_str(&format!("\n{PAIR_PROMPT}"));
    lines
}

/// What `caudra serve pair --interface` says when no link has `wanted` as
/// its interface or address: the ones it may name instead.
pub fn no_interface_line(wanted: &str, links: &[PairChoice]) -> String {
    let choices: Vec<String> = links
        .iter()
        .map(|link| format!("{} ({})", link.interface, link.host()))
        .collect();
    format!(
        "{NO_INTERFACE}{wanted}. {CHOOSE_INTERFACE}{}",
        choices.join(", ")
    )
}

/// What `caudra serve pair` says when the server it found has no address
/// another device reaches: why, then how to restart it on one.
pub fn no_pair_line(listens_beyond_loopback: bool) -> String {
    let why = if listens_beyond_loopback {
        NO_REACHABLE_ADDRESS
    } else {
        LOOPBACK_ONLY
    };
    format!("{why} {REBIND_ADVICE}")
}

/// A server listening on its own runtime until SIGINT, SIGTERM, SIGHUP,
/// `POST /api/shutdown`, or drop, which all run the same stop.
pub struct Server {
    url: ServerUrl,
    pair_interfaces: Vec<PairInterface>,
    listens_beyond_loopback: bool,
    auth: Arc<Auth>,
    stop: CancellationToken,
    cause: StopCause,
    restarts: Option<Restarts>,
    runtime: Handle,
    thread: Option<JoinHandle<Result<(), ServeError>>>,
    #[cfg(test)]
    links: Option<Arc<LinkHub>>,
    #[cfg(test)]
    triggers: Arc<Triggers>,
    #[cfg(test)]
    state: Weak<AppState>,
    #[cfg(all(test, caudra_computers))]
    computers: Arc<ComputerService>,
    #[cfg(all(test, caudra_computers))]
    sessions_reach: Arc<dyn ComputerReach>,
}

/// Whom a server answers besides loopback and the addresses it listens on:
/// more names a browser may reach it under, the origins of pages besides
/// its own that may send it requests that change something, and the
/// `caudra connect` relay and how to reach it, from the environment when
/// `None`, where the server may push to the mobile apps, and how it routes
/// mail between linked processes.
#[derive(Default)]
pub struct Access {
    /// Resolves the model a new ACP session would use, including startup overrides.
    pub default_model: Option<setup::DefaultModel>,
    pub allowed_hosts: Vec<Host<String>>,
    pub allowed_origins: Vec<String>,
    pub connect: ConnectConfig,
    pub connect_network: Option<RelayNetwork>,
    pub messaging: Messaging,
    pub push: PushConfig,
    /// Keeps the global memory collections the server shares in step with
    /// its nodes. `caudra serve` always does, and tests that need no memory
    /// database leave it off.
    pub memory: bool,
    /// How the server restarts in place, `None` when it cannot.
    pub restarts: Option<Restarts>,
    /// What the computers this machine runs get by default, and how many may run.
    pub computers: ComputersConfig,
    /// Where app frames read their runtime, in place of the embedded web UI build.
    #[cfg(test)]
    pub(crate) app_frame_runtime: Option<PathBuf>,
    /// Pushes only to a push service on loopback whose certificate one of
    /// these authorities issued.
    #[cfg(test)]
    pub(crate) push_roots: Option<String>,
    /// What asks a session's holder to let go of it for a take-over, in
    /// place of the server's links.
    #[cfg(test)]
    pub(crate) releaser: Option<Arc<dyn Releaser>>,
    /// Where the provider accounts list reads from, in place of the providers' registry.
    #[cfg(test)]
    pub(crate) provider_accounts: Option<Arc<dyn PoolSource>>,
    /// The global `caudra.toml` the settings routes edit, in place of the
    /// user's.
    #[cfg(test)]
    pub(crate) config_path: Option<PathBuf>,
    /// Where the library routes read and write, in place of the user's
    /// directories.
    #[cfg(test)]
    pub(crate) library: Option<LibraryRoots>,
    /// How long a quota refresh waits on the nodes it asks, in place of
    /// the defaults.
    #[cfg(test)]
    pub(crate) node_deadlines: Option<NodeDeadlines>,
    /// Starts no mail routing, apps scheduler, apps health watch or
    /// supervision of computers, so nothing opens the sessions database until
    /// a request does.
    #[cfg(test)]
    pub(crate) idle: bool,
}

/// Agent messaging: the server routes mail between the messaging sessions
/// of the processes linked to it, its own `host`'s among them once that
/// started.
#[derive(Default)]
pub struct Messaging {
    pub host: Option<PeerHost>,
    pub config: MessagingConfig,
}

/// What the clients of one listener may hold: how long a connection lasts,
/// and how many connections they share.
pub(crate) struct Limits {
    pub lifetime: Duration,
    pub connections: u32,
}

impl Server {
    /// Listens on `addr` before it returns, so a client may connect at once.
    /// With a `claim`, it also listens on the claim's socket on Unix, and
    /// then publishes both. Port 0 picks a free port. Each ACP socket is one
    /// more client of `acp`. The session routes read `state_dir`, which also
    /// keeps the signed-in devices, and the event stream learns session status
    /// from `status`. The Docs panel reads `docs`. Integrations send through
    /// `integrations`.
    #[expect(
        clippy::too_many_arguments,
        reason = "each argument is one independent part the server is built from"
    )]
    pub(crate) fn start(
        addr: SocketAddr,
        state_dir: StateDir,
        claim: Option<Instance>,
        limits: Limits,
        socket_limits: SocketLimits,
        access: Access,
        acp: Arc<dyn AcpConnector>,
        projects: Projects,
        status: StatusFeed,
        docs: DocsLibrary,
        integrations: Arc<dyn Transport>,
    ) -> Result<Self, ServeError> {
        #[cfg(unix)]
        reap_own_children()?;
        let (listener, dual_stack) = listen(addr).map_err(|source| match source.kind() {
            io::ErrorKind::AddrInUse => ServeError::PortInUse {
                addr,
                holder: port_holder(addr),
            },
            _ => ServeError::Bind { addr, source },
        })?;
        listener.set_nonblocking(true)?;
        let bound = listener.local_addr()?;
        let url = ServerUrl::from(bound);
        #[cfg(unix)]
        let mut claim = claim;
        #[cfg(unix)]
        let control = claim.as_mut().map(Instance::listen).transpose()?;
        let stop = CancellationToken::new();
        let devices = Devices::load(
            &state_dir.persistent_path().join(SERVE_DIRECTORY),
            stop.clone(),
            Timestamp::now(),
        )?;
        let auth = Arc::new(Auth::new(Secret::generate()?, devices));
        let pairing = match PairingKey::open(&state_dir.persistent_path().join(SERVE_DIRECTORY)) {
            Ok((key, KeyAge::New)) if !auth.devices().list(None, Timestamp::now()).is_empty() => {
                print_warning(format_args!("{WARNING}{NEW_PAIRING_KEY}"));
                Ok(key)
            }
            Ok((key, _)) => Ok(key),
            Err(error) => {
                tracing::warn!(%error, "the server starts without a pairing key");
                let unavailable = PairingUnavailable::from(error);
                print_warning(format_args!("{WARNING}{unavailable}"));
                Err(unavailable)
            }
        };
        let push = push::sender(&state_dir.persistent_path().join(SERVE_DIRECTORY), &access);
        let provider_accounts = Arc::new(ProviderAccountPools::new(provider_accounts::source(
            &access,
        )));
        let vault_quota = Arc::new(VaultQuota::new(
            provider_accounts::source(&access),
            node_deadlines(&access),
        ));
        let config_path = settings::config_path(&access);
        let library = library::roots(&access, &state_dir);
        let pair_interfaces = pair_interfaces(bound, dual_stack);
        let link_addresses: Vec<_> = pair_interfaces
            .iter()
            .filter_map(|interface| Url::parse(&format!("{HTTP_SCHEME}{}", interface.address)).ok())
            .collect();
        let links = LinkHub::open(
            state_dir.persistent_path(),
            Arc::clone(&auth),
            stop.clone(),
            library.clone(),
        )
        .and_then(|hub| {
            hub.set_addresses(&link_addresses)?;
            install_hub_side(Arc::clone(hub.lent_env()));
            Ok(Arc::new(hub))
        })
        .inspect_err(|unavailable| {
            tracing::warn!(reason = %unavailable, "the server starts without linking");
            print_warning(format_args!("{WARNING}{unavailable}"));
        });
        #[cfg(not(test))]
        let idle = false;
        #[cfg(test)]
        let idle = access.idle;
        if let Some(config) = &config_path
            && !idle
        {
            spaces::hand_over_leftovers(&state_dir, config);
        }
        if let Ok(links) = &links
            && !idle
        {
            links.route_mail(&access.messaging.config);
            if let Some(host) = &access.messaging.host {
                links.host_mail(host);
            }
        }
        if let Ok(links) = &links
            && access.memory
        {
            links.share_memory();
        }
        let links_at_stop = links.as_ref().ok().cloned();
        #[cfg(test)]
        let links_held = links_at_stop.clone();
        let connect = Arc::new(Connect::new(
            access.connect,
            access
                .connect_network
                .unwrap_or_else(RelayNetwork::from_env),
            state_dir.persistent_path(),
            links.as_ref().ok().cloned(),
        ));
        let listens_beyond_loopback = !bound.ip().is_loopback();
        let reachable = pair_interfaces
            .iter()
            .map(|interface| interface.address.ip())
            .collect();
        let stop_deadline = socket_limits.stop_deadline;
        let sockets = Arc::new(Sockets::new(socket_limits));
        let terminals = projects.terminals();
        #[cfg(unix)]
        terminals.adopt();
        let projects = Arc::new(projects);
        if let Ok(links) = &links {
            links.lend_local_roots_to(Arc::clone(&projects));
        }
        let info = ServerInfo {
            version: VERSION.to_owned(),
            pid: process::id(),
            started_at: Timestamp::now(),
            ephemeral: state_dir.is_ephemeral(),
            web_ui: web_ui_build(),
            host: link::machine_name(),
            name: None,
            node_id: links.as_ref().ok().map(|links| links.own_id().to_string()),
        };
        let hub_name = HubName::open(&state_dir.persistent_path().join(SERVE_DIRECTORY), info)?;
        let runtime = Builder::new_multi_thread()
            .worker_threads(WORKER_THREADS)
            .thread_name(THREAD_NAME)
            .enable_all()
            .build()?;
        // The hub owns the local node. A strong link back through take-overs
        // would keep the hub's mail store and its database lock past stop.
        let releaser = links
            .as_ref()
            .ok()
            .map(|links| Arc::new(Arc::downgrade(links)) as Arc<dyn Releaser>);
        #[cfg(test)]
        let releaser = access.releaser.clone().or(releaser);
        let take_overs = TakeOvers::new(releaser);
        let live = Arc::new(Live::new(
            status.clone(),
            links.as_ref().ok().cloned(),
            state_dir.clone(),
            Timing::STANDARD,
            Timestamp::now,
        ));
        let device_sessions = Arc::new(DeviceSessions::load(
            &state_dir.persistent_path().join(SERVE_DIRECTORY),
        ));
        let (notices, waiting) = push.as_ref().ok().map(|_| AppNotices::channel()).unzip();
        #[cfg(not(test))]
        let apps = AppFrames::new(state_dir.clone(), notices.clone());
        #[cfg(test)]
        let apps = match access.app_frame_runtime.clone() {
            Some(runtime) => AppFrames::with_runtime(state_dir.clone(), runtime, notices.clone()),
            None => AppFrames::new(state_dir.clone(), notices.clone()),
        };
        let apps = Arc::new(apps);
        #[cfg(caudra_computers)]
        let computers = Arc::new(ComputerService::new(
            state_dir.clone(),
            access.computers,
            projects.changes().clone(),
            stop.clone(),
        ));
        let (serving, signals, events) = {
            let _context = runtime.enter();
            let events = EventHub::start(
                status.clone(),
                Arc::clone(&acp),
                state_dir.clone(),
                links.as_ref().ok().cloned(),
                hub_name.subscribe(),
                Arc::clone(&projects),
                auth.devices().changes(),
                Arc::clone(&apps),
                links
                    .as_ref()
                    .ok()
                    .filter(|links| links.mail_router().is_some())
                    .map(|links| links.inbox_changes()),
                stop.clone(),
            );
            tokio::spawn(Arc::clone(auth.devices()).expire_when_due(Timestamp::now));
            if let (Ok(push), Some(waiting)) = (&push, waiting) {
                #[cfg(caudra_computers)]
                let desktop_waits = Some(computers.desktop_waits());
                #[cfg(not(caudra_computers))]
                let desktop_waits = None;
                Notifier {
                    host: Arc::clone(&acp),
                    live: Arc::clone(&live),
                    push: Arc::clone(push),
                    devices: Arc::clone(auth.devices()),
                    device_sessions: Arc::clone(&device_sessions),
                    sockets: Arc::clone(&sockets),
                    feed: status.clone(),
                    links: links.as_ref().ok().cloned(),
                    browsers: projects.browsers(),
                    desktops: desktop_waits,
                }
                .start(waiting, stop.clone());
                LiveNotifier::new(
                    Arc::clone(&live),
                    Arc::clone(push),
                    Arc::clone(auth.devices()),
                )
                .start(stop.clone());
            }
            if apps.pushes() && !idle {
                tokio::spawn(Arc::clone(&apps).watch_health(stop.clone()));
            }
            let serving = Serving {
                web: Pool::new(web_listener(TcpListener::from_std(listener)?), limits),
                #[cfg(unix)]
                control: control.map(control_pool).transpose()?,
                claim,
                sockets: Arc::clone(&sockets),
                stop: stop.clone(),
            };
            (serving, StopSignals::register()?, events)
        };
        let changing = projects.changing();
        let browsers = projects.browsers();
        runtime.spawn(Arc::clone(&browsers).stop_when_idle(stop.clone()));
        browser::serve_sessions(Arc::clone(&browsers), runtime.handle().clone());
        #[cfg(caudra_computers)]
        {
            if let Ok(links) = &links {
                runtime.spawn(Arc::clone(links).reconcile_local_revocations());
                if !idle {
                    runtime.spawn(Arc::clone(links).supervise_computers(Arc::clone(&computers)));
                }
            }
            runtime.spawn(Arc::clone(&computers).reconcile());
            runtime.spawn(Arc::clone(&computers).stop_idle(Arc::clone(&terminals)));
            if let Ok(links) = &links {
                let (links, computers, stop) =
                    (Arc::clone(links), Arc::clone(&computers), stop.clone());
                runtime.spawn(async move {
                    tokio::select! {
                        () = link::keep_own_firewalls(links, computers) => {}
                        () = stop.cancelled() => {}
                    }
                });
            }
        }
        #[cfg(all(test, caudra_computers))]
        let computers_held = Arc::clone(&computers);
        let cause = StopCause::default();
        runtime.spawn(hear_stop_requests(
            signals,
            stop.clone(),
            Arc::clone(&changing),
            cause.clone(),
        ));
        let node_state = Arc::new(NodeState {
            auth: Arc::clone(&auth),
            stop: stop.clone(),
            sockets: Arc::clone(&sockets),
            host: Arc::clone(&acp),
            terminals: Arc::clone(&terminals),
            state_dir: state_dir.clone(),
            projects,
            take_overs,
            frame_prefix: SELF_FRAME_PREFIX.to_owned(),
            kind: ProcessKind::Server,
            policy: None,
            diffs: Arc::default(),
            pages: Default::default(),
            merges: Arc::default(),
            provider_accounts,
            config_path: config_path.clone(),
            managers: None,
            limits: None,
            model_tests: Arc::default(),
            speed_fits: Arc::default(),
            mcp_sign_ins: McpSignIns::default(),
            hub_lending: links
                .as_ref()
                .ok()
                .map(|links| Arc::clone(links.hub_provider_accounts())),
            hub_links: links.as_ref().ok().map(Arc::downgrade),
            tuis: None,
            library,
            #[cfg(caudra_computers)]
            computers: Some(computers),
        });
        let own_node: Arc<dyn Node> = Arc::new(LocalNode::new(Arc::clone(&node_state)));
        if let Ok(links) = &links {
            let sessions = HostedSessions::new(Arc::clone(&acp), status.clone(), state_dir.clone());
            links.host_natively(Arc::clone(&own_node), Arc::new(sessions));
            links.wake_agents(Arc::clone(&own_node), runtime.handle().clone());
            runtime.spawn(Arc::clone(links).watch_spaces());
        }
        let mail = links.as_ref().ok().and_then(|links| {
            let router = links.mail_router()?;
            Some(Arc::new(MailIngress::new(
                state_dir.clone(),
                router,
                links.own_mail_node(),
                Arc::clone(links.budgets()),
            )))
        });
        if let Some(mail) = &mail {
            runtime.spawn(Arc::clone(mail).sweep_until(stop.clone()));
        }
        let host = Arc::clone(&acp);
        let commissioner = Commissioner::new(
            move |input, output, controller| {
                host.connect(
                    input,
                    output,
                    SOCKET_LIMITS.max_frame_bytes,
                    Some(controller),
                )
                .is_some()
            },
            runtime.handle().clone(),
            status,
        );
        let triggers = Arc::new(Triggers::new(
            state_dir.clone(),
            commissioner,
            mail.clone(),
            notices,
        ));
        if !idle {
            runtime.spawn(Arc::clone(&triggers).run(stop.clone()));
        }
        #[cfg(test)]
        let triggers_held = Arc::clone(&triggers);
        let state = Arc::new(AppState {
            default_model: access.default_model,
            host: Arc::clone(&acp),
            mail,
            auth: Arc::clone(&auth),
            hub_name,
            docs,
            integrations: Arc::new(Hub::open(state_dir.clone(), Http::standard(integrations))),
            stop: stop.clone(),
            cause: cause.clone(),
            restarts: access.restarts.clone(),
            sockets,
            nodes: Nodes::new(own_node, links),
            #[cfg(caudra_computers)]
            transfers: Transfers::default(),
            events,
            hosts: Hosts::new(reachable, &access.allowed_hosts),
            allowed_origins: access.allowed_origins,
            pair_interfaces: pair_interfaces.clone(),
            listens_beyond_loopback,
            connect: Arc::clone(&connect),
            push,
            live,
            pairing,
            device_sessions,
            vault_quota,
            apps,
            triggers,
            state_dir: state_dir.clone(),
            config_path,
        });
        #[cfg(caudra_computers)]
        state.transfers.recover(&state, runtime.handle());
        #[cfg(caudra_computers)]
        runtime.spawn(sync::worker(Arc::clone(&state)));
        #[cfg(caudra_computers)]
        runtime.spawn(settle::worker(Arc::clone(&state)));
        #[cfg(all(not(test), caudra_computers))]
        computer_reach::serve_sessions(&node_state, &state, runtime.handle().clone());
        #[cfg(all(test, caudra_computers))]
        let sessions_reach =
            computer_reach::serve_sessions(&node_state, &state, runtime.handle().clone());
        drop(node_state);
        #[cfg(test)]
        let state_held = Arc::downgrade(&state);
        let router = routes::router(state);
        connect.serve(router.clone(), stop.clone(), runtime.handle().clone());
        if let Some(instance) = &serving.claim {
            instance.publish(&url, auth.secret())?;
        }
        let handle = runtime.handle().clone();
        let thread = thread::Builder::new()
            .name(THREAD_NAME.to_owned())
            .spawn(move || {
                let claim = runtime.block_on(serving.run(router));
                runtime.block_on(browsers.stop_all());
                let writer = SessionWriter::running(&state_dir);
                let sessions = stop_sessions(acp);
                terminals.close_every();
                let runtime_stopped = match finish_worktree_changes(&changing) {
                    Ok(()) => stop_runtime(runtime),
                    Err(unfinished) => {
                        runtime.shutdown_background();
                        Err(unfinished)
                    }
                };
                let stopped =
                    sessions_stopped(sessions, stop_deadline, writer).and(runtime_stopped);
                release_apps(&state_dir);
                if let Some(links) = links_at_stop {
                    links.note_seen_at_stop();
                }
                if sessions_may_run(&stopped) {
                    tracing::error!(
                        ?stopped,
                        "sessions still running; the serve lock stays held until the process exits"
                    );
                    if let Some(claim) = claim {
                        claim.hold_until_exit();
                    }
                }
                stopped
            })?;
        Ok(Self {
            url,
            pair_interfaces,
            listens_beyond_loopback,
            auth,
            stop,
            cause,
            restarts: access.restarts,
            runtime: handle,
            thread: Some(thread),
            #[cfg(test)]
            links: links_held,
            #[cfg(test)]
            triggers: triggers_held,
            #[cfg(test)]
            state: state_held,
            #[cfg(all(test, caudra_computers))]
            computers: computers_held,
            #[cfg(all(test, caudra_computers))]
            sessions_reach,
        })
    }

    #[cfg(all(test, caudra_computers))]
    pub(crate) fn computers(&self) -> &Arc<ComputerService> {
        &self.computers
    }

    /// How the sessions this server hosts reach computers, trusted with the session they name.
    #[cfg(all(test, caudra_computers))]
    pub(crate) fn sessions_reach(&self) -> &Arc<dyn ComputerReach> {
        &self.sessions_reach
    }

    /// What the routes serve from, while the server runs.
    #[cfg(test)]
    pub(crate) fn state(&self) -> Arc<AppState> {
        self.state.upgrade().expect("the server stopped")
    }

    /// The apps' scheduler.
    #[cfg(test)]
    pub(crate) fn triggers(&self) -> &Arc<Triggers> {
        &self.triggers
    }

    /// The hub that links nodes, unless linking did not start.
    #[cfg(test)]
    pub(crate) fn links(&self) -> Option<&Arc<LinkHub>> {
        self.links.as_ref()
    }

    #[cfg(test)]
    pub(crate) fn url(&self) -> &ServerUrl {
        &self.url
    }

    #[cfg(test)]
    pub(crate) fn secret(&self) -> &Secret {
        self.auth.secret()
    }

    /// What the server's own terminal drives it with while it runs.
    pub fn controls(&self) -> Controls {
        Controls {
            url: self.url.clone(),
            pair_interfaces: self.pair_interfaces.clone(),
            listens_beyond_loopback: self.listens_beyond_loopback,
            auth: Arc::clone(&self.auth),
            stop: self.stop.clone(),
            cause: self.cause.clone(),
            restarts: self.restarts.clone(),
        }
    }

    /// What a started server prints, as [`ReadyScreen`] says, with fresh
    /// codes, in `look`. On an address beyond loopback, the links for every
    /// other interface follow this machine's.
    pub fn ready_screen(&self, look: Look) -> Result<ReadyScreen, ServeError> {
        let local = self.auth.mint_login_code(Instant::now())?;
        let screen = ReadyScreen::new(
            local.code.login_url(&self.url),
            self.url.to_string(),
            local.pairing,
            look,
        );
        let Some((links, pairing)) = self.controls().minted_pair_links()? else {
            return Ok(screen);
        };
        Ok(screen.with_pair_links(links, pairing))
    }

    /// Prints `screen`, and on a terminal redraws it as each of its links
    /// signs a device in, runs out, or is spent by signing out every device.
    pub fn show_ready(&self, screen: ReadyScreen) {
        let pairings = screen.pairings();
        console::show_ready(screen);
        for pairing in pairings {
            let auth = Arc::clone(&self.auth);
            let stop = self.stop.clone();
            self.runtime.spawn(async move {
                let settled = async {
                    loop {
                        match auth
                            .pairing_state(&pairing, &Principal::Cli, LOGIN_CODE_LIFETIME)
                            .await
                        {
                            Some(PairingState::Pending) => {}
                            settled => return settled,
                        }
                    }
                };
                let state = tokio::select! {
                    () = stop.cancelled() => return,
                    state = settled => state,
                };
                if let Some(state @ (PairingState::Expired | PairingState::Cancelled)) = state {
                    console::settled(&pairing, &state);
                }
            });
        }
    }

    /// What tells, once [`Self::wait`] returned, the signal that stopped
    /// the server.
    pub fn stop_cause(&self) -> StopCause {
        self.cause.clone()
    }

    /// Blocks until a stop is requested and the server has wound down: its
    /// sockets closed, its sessions stopped, and its claim let go.
    pub fn wait(mut self) -> Result<(), ServeError> {
        self.join()
    }

    /// Runs the stop now, and blocks until it ends, as [`Self::wait`] does.
    pub fn stop(mut self) -> Result<(), ServeError> {
        self.stop.cancel();
        self.join()
    }

    fn join(&mut self) -> Result<(), ServeError> {
        let Some(thread) = self.thread.take() else {
            return Ok(());
        };
        match thread.join() {
            Ok(stopped) => stopped,
            Err(_) if thread::panicking() => {
                tracing::error!("the server thread panicked while this one unwound");
                Ok(())
            }
            Err(payload) => panic::resume_unwind(payload),
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.cancel();
        if let Err(error) = self.join() {
            tracing::error!(%error, "the server stopped uncleanly");
        }
    }
}

/// What a running server's own terminal drives it with: fresh sign-in
/// links, a restart in place, and a stop.
#[derive(Clone)]
pub struct Controls {
    url: ServerUrl,
    pair_interfaces: Vec<PairInterface>,
    listens_beyond_loopback: bool,
    auth: Arc<Auth>,
    stop: CancellationToken,
    cause: StopCause,
    restarts: Option<Restarts>,
}

impl Controls {
    /// A fresh link that signs one browser in.
    pub fn login_url(&self) -> Result<String, ServeError> {
        Ok(self
            .auth
            .mint_login_code(Instant::now())?
            .code
            .login_url(&self.url))
    }

    /// Links for other devices, all with one fresh code, at every interface
    /// but loopback, or why no other device reaches this server and how to
    /// restart it on an address one does.
    pub fn pair_links(&self) -> Result<Result<Vec<PairChoice>, String>, ServeError> {
        Ok(self
            .minted_pair_links()?
            .map(|(links, _)| links)
            .ok_or_else(|| no_pair_line(self.listens_beyond_loopback)))
    }

    fn minted_pair_links(&self) -> Result<Option<(Vec<PairChoice>, PairingId)>, ServeError> {
        let others: Vec<PairInterface> = self
            .pair_interfaces
            .iter()
            .filter(|interface| !interface.address.ip().is_loopback())
            .cloned()
            .collect();
        if others.is_empty() {
            return Ok(None);
        }
        let pair = self.auth.mint_login_code(Instant::now())?;
        Ok(Some((pair.code.pair_choices(&others, None), pair.pairing)))
    }

    /// Checks the binary, then stops the server for a restart in place, or
    /// says why it keeps serving instead. Blocks while the check runs.
    pub fn restart(&self) -> Result<(), String> {
        restart::restart_in_place(
            self.restarts.as_ref(),
            &self.stop,
            &self.cause,
            TERMINAL_SOURCE,
            false,
        )
    }

    /// Stops the server as `signal` would.
    pub fn stop(&self, signal: StopSignal) {
        stop_from_terminal(&self.stop, &self.cause, signal);
    }

    pub fn stopping(&self) -> bool {
        self.stop.is_cancelled()
    }
}

/// Stops a server or node as `signal` would, asked for from the terminal
/// it runs in.
fn stop_from_terminal(stop: &CancellationToken, cause: &StopCause, signal: StopSignal) {
    cause.stopped_by(signal);
    tracing::info!(%signal, source = TERMINAL_SOURCE, "stop requested");
    stop.cancel();
}

/// Refuses new worktree changes, then waits for those already let in, up
/// to the [`WORKTREE_LIFETIME`] each may take, so none is cut off with its
/// sessions leased and unmoved, and says so past a moment. A second stop
/// request ends the wait at once. Then the git still running, even for a
/// change that ended once its git ran out of time, is killed, and the
/// stop is unclean unless all of it ended.
fn finish_worktree_changes(changing: &Changing) -> Result<(), ServeError> {
    let started = Instant::now();
    changing.close();
    let ended = changing.ended_within(CHANGES_NOTICED_AFTER) || {
        print_line(FINISHING_CHANGES_LINE);
        changing.ended_within(WORKTREE_LIFETIME.saturating_sub(started.elapsed()))
    };
    if !ended {
        tracing::error!(lifetime = ?WORKTREE_LIFETIME, "a worktree change still ran at stop");
    }
    let killed = changing.kill_within(GIT_KILLED_WITHIN);
    if !killed {
        tracing::error!(within = ?GIT_KILLED_WITHIN, "worktree git still ran once killed");
    }
    if ended && killed {
        Ok(())
    } else {
        Err(ServeError::ChangesUnfinished)
    }
}

/// Stops the server at the first stop request, which `cause` keeps unless
/// the server was already stopping, and ends its wait for the worktree
/// changes at any after it.
async fn hear_stop_requests(
    mut requests: impl StopRequests,
    stop: CancellationToken,
    changing: Arc<Changing>,
    cause: StopCause,
) {
    loop {
        let request = requests.recv().await;
        if stop.is_cancelled() {
            tracing::warn!(
                %request,
                "stop requested again; not waiting for worktree changes"
            );
            changing.cut_short();
            return;
        }
        tracing::info!(%request, "stop requested");
        cause.stopped_by(request);
        stop.cancel();
    }
}

/// Where the requests to stop the server come from.
trait StopRequests: Send + 'static {
    fn recv(&mut self) -> impl Future<Output = StopSignal> + Send;
}

/// A signal that asks a server or node to stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopSignal {
    /// Ctrl+C in the terminal it runs in.
    #[cfg(unix)]
    Interrupt,
    #[cfg(unix)]
    Terminate,
    #[cfg(unix)]
    Hangup,
    #[cfg(windows)]
    CtrlC,
    #[cfg(windows)]
    ConsoleClosed,
}

impl Display for StopSignal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            #[cfg(unix)]
            Self::Interrupt => SIGINT,
            #[cfg(unix)]
            Self::Terminate => SIGTERM,
            #[cfg(unix)]
            Self::Hangup => SIGHUP,
            #[cfg(windows)]
            Self::CtrlC => CTRL_C,
            #[cfg(windows)]
            Self::ConsoleClosed => CTRL_CLOSE,
        })
    }
}

#[derive(Clone, Copy, Debug)]
struct Stopped {
    signal: Option<StopSignal>,
    restart: bool,
}

/// The signal that stopped a server or node, and whether it restarts, kept
/// for after the stop. A stop asked for any other way, such as `--replace`,
/// `POST /api/shutdown`, `POST /api/restart`, or [`Server::stop`], has no
/// signal.
#[derive(Clone, Debug, Default)]
pub struct StopCause(Arc<OnceLock<Stopped>>);

impl StopCause {
    pub fn signal(&self) -> Option<StopSignal> {
        self.0.get().and_then(|stopped| stopped.signal)
    }

    /// Whether the process starts its binary again once the server stopped.
    pub fn restarts(&self) -> bool {
        self.0.get().is_some_and(|stopped| stopped.restart)
    }

    /// Records a stop `signal` asked for, unless another stop came first.
    fn stopped_by(&self, signal: StopSignal) {
        self.0.get_or_init(|| Stopped {
            signal: Some(signal),
            restart: false,
        });
    }

    /// Records a restart asked for without a signal, `false` when another
    /// stop came first.
    pub(crate) fn restart(&self) -> bool {
        self.0
            .set(Stopped {
                signal: None,
                restart: true,
            })
            .is_ok()
    }
}

/// Stops the runtime, leaving blocking work that outlasts
/// [`RUNTIME_STOP_BUDGET`] running, which fails the stop: a stop that reached
/// the budget may have left some.
fn stop_runtime(runtime: Runtime) -> Result<(), ServeError> {
    let started = Instant::now();
    runtime.shutdown_timeout(RUNTIME_STOP_BUDGET);
    if started.elapsed() < RUNTIME_STOP_BUDGET {
        return Ok(());
    }
    tracing::error!(budget = ?RUNTIME_STOP_BUDGET, "blocking work still running at stop");
    Err(ServeError::WorkStillRunning {
        budget: RUNTIME_STOP_BUDGET,
    })
}

/// Begins stopping the sessions on a thread of their own, so a stop that
/// never returns costs the server its deadline, not its exit.
fn stop_sessions(acp: Arc<dyn AcpConnector>) -> io::Result<Receiver<Result<(), AcpStopError>>> {
    let (stopped, stopping) = mpsc::channel();
    thread::Builder::new()
        .name(STOP_THREAD_NAME.to_owned())
        .spawn(move || {
            let _ = stopped.send(acp.shutdown());
        })?;
    Ok(stopping)
}

/// Waits up to `deadline` for the sessions' stop, then for what they handed
/// their storage `writer` to be on disk, a session still stopping included,
/// so the process exits with none of it unwritten.
fn sessions_stopped(
    stopping: io::Result<Receiver<Result<(), AcpStopError>>>,
    deadline: Duration,
    writer: Option<Arc<SessionWriter>>,
) -> Result<(), ServeError> {
    let stopped = match stopping?.recv_timeout(deadline) {
        Ok(stopped) => stopped.map_err(ServeError::AcpStop),
        Err(RecvTimeoutError::Timeout) => Err(ServeError::AcpStopTimedOut { deadline }),
        Err(RecvTimeoutError::Disconnected) => Err(ServeError::AcpStop(STOP_PANICKED.into())),
    };
    if let Some(writer) = writer
        && let Err(error) = writer.settle_before_exit()
    {
        tracing::warn!(%error, "storage writer did not settle before the server stopped");
    }
    stopped
}

/// Listens on `addr`, and says whether it also takes IPv4 connections for
/// an IPv6 wildcard. It does where the system lets it, as on Linux, macOS
/// and Windows, rather than by each system's default.
fn listen(addr: SocketAddr) -> io::Result<(net::TcpListener, bool)> {
    let socket = Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP))?;
    let dual_stack = matches!(addr, SocketAddr::V6(v6) if v6.ip().is_unspecified())
        && socket
            .set_only_v6(false)
            .inspect_err(|error| {
                tracing::warn!(%error, "the IPv6 wildcard takes IPv6 connections only");
            })
            .is_ok();
    #[cfg(unix)]
    socket.set_reuse_address(true)?;
    #[cfg(windows)]
    exclusive_address_use(&socket)?;
    socket.bind(&addr.into())?;
    socket.listen(LISTEN_BACKLOG)?;
    Ok((socket.into(), dual_stack))
}

/// Keeps another process, whatever user it runs as, from binding the same
/// port beside this one on a more specific address.
#[cfg(windows)]
fn exclusive_address_use(socket: &Socket) -> io::Result<()> {
    let enabled: i32 = 1;
    // SAFETY: an option of a socket open while `socket` lives, read from a
    // value that lives through the call.
    let set = unsafe {
        setsockopt(
            socket.as_raw_socket() as usize,
            SOL_SOCKET,
            SO_EXCLUSIVEADDRUSE,
            (&raw const enabled).cast(),
            size_of::<i32>() as i32,
        )
    };
    if set != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Who sent a request, as the line a sign-in prints names them.
#[derive(Clone)]
pub(crate) enum Peer {
    Network(SocketAddr),
    /// A process of this user on the state's socket.
    #[cfg(unix)]
    ControlSocket(ControlPeer),
}

/// An IPv4 peer of the IPv6 wildcard shows as IPv4, not in its mapped form.
impl From<SocketAddr> for Peer {
    fn from(addr: SocketAddr) -> Self {
        Self::Network(SocketAddr::new(addr.ip().to_canonical(), addr.port()))
    }
}

/// A connection to the state's socket, from the process the kernel named at its other end when it
/// connected.
#[cfg(unix)]
#[derive(Clone, Copy, Default)]
pub(crate) struct ControlPeer {
    #[cfg(caudra_computers)]
    pub(crate) process: Option<PeerProcess>,
}

/// A process by its ID and the time it started, which no later process reusing the ID shares. A
/// Unix socket keeps the credentials of the process that connected for its whole life, even after
/// that process exits and a child that inherited the socket writes to it.
#[cfg(caudra_computers)]
#[derive(Clone, Copy)]
pub(crate) struct PeerProcess {
    pub(crate) pid: u32,
    pub(crate) started: u64,
}

#[cfg(unix)]
impl ControlPeer {
    #[cfg(caudra_computers)]
    fn of(pid: Option<i32>) -> Self {
        let process = pid
            .and_then(|pid| u32::try_from(pid).ok())
            .filter(|&pid| pid != 0)
            .and_then(|pid| {
                let started = process_started(pid)
                    .inspect_err(|error| tracing::debug!(pid, %error, "{PEER_NOT_TIMED}"))
                    .ok()?;
                Some(PeerProcess { pid, started })
            });
        Self { process }
    }

    #[cfg(not(caudra_computers))]
    fn of(_pid: Option<i32>) -> Self {
        Self::default()
    }
}

#[cfg(unix)]
impl From<ControlPeer> for Peer {
    fn from(peer: ControlPeer) -> Self {
        Self::ControlSocket(peer)
    }
}

impl Display for Peer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Network(addr) => addr.fmt(formatter),
            #[cfg(unix)]
            Self::ControlSocket { .. } => formatter.write_str(CONTROL_PEER),
        }
    }
}

/// Whether a connection runs over Tailscale, which encrypts it end to end:
/// both of its addresses are tailnet addresses.
#[derive(Clone, Copy)]
pub(crate) struct Tailnet(pub bool);

impl Tailnet {
    fn between(peer: &Peer, local: Option<IpAddr>) -> Self {
        Self(match (peer, local) {
            (Peer::Network(remote), Some(local)) => {
                is_tailscale(remote.ip()) && is_tailscale(local.to_canonical())
            }
            _ => false,
        })
    }
}

/// The socket address a connection reached the server at: one of the
/// listener's own, never one a client names. A connection through the
/// control socket or the `caudra connect` tunnel has none.
#[derive(Clone)]
pub(crate) struct Local(pub Option<SocketAddr>);

/// The address a connection reached the server at, if it has one.
trait LocalAddr {
    fn local(&self) -> Option<SocketAddr>;
}

impl LocalAddr for TcpStream {
    fn local(&self) -> Option<SocketAddr> {
        self.local_addr()
            .ok()
            .map(|addr| SocketAddr::new(addr.ip().to_canonical(), addr.port()))
    }
}

#[cfg(unix)]
impl LocalAddr for UnixStream {
    fn local(&self) -> Option<SocketAddr> {
        None
    }
}

/// A Unix socket listener that drops each connection from a process of
/// another user before reading anything from it.
#[cfg(unix)]
struct OwnUser(UnixListener);

#[cfg(unix)]
impl Listener for OwnUser {
    type Io = UnixStream;
    type Addr = ControlPeer;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (stream, _) = Listener::accept(&mut self.0).await;
            match stream.peer_cred() {
                Ok(peer) if peer.uid() == geteuid().as_raw() => {
                    return (stream, ControlPeer::of(peer.pid()));
                }
                Ok(peer) => tracing::warn!(uid = peer.uid(), "refused another user's connection"),
                Err(error) => tracing::debug!(%error, "dropped a connection with no peer"),
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        Ok(ControlPeer::default())
    }
}

/// How a connection reached the server: at one of its own listeners, or
/// through the `caudra connect` tunnel, whose clients may be anyone on the
/// internet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ingress {
    Direct,
    Connect,
}

/// How an [`Ingress::Connect`] connection reached the server: through the
/// relay, or past it at the direct endpoint, from the internet or from a
/// tailnet or local network, [`RoutePath::Tailscale`] or [`RoutePath::Lan`].
/// A request that carries none came through the relay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConnectPath {
    Relayed,
    Direct(DirectVia),
    Nearby(RoutePath),
}

/// Hands each request on a connection the [`Peer`] at its other end, the
/// [`Local`] address it reached, whether it runs over [`Tailnet`], its
/// [`Ingress`], its [`ConnectPath`] when it has one, and its [`Lifetime`].
struct WithPeer<S> {
    service: S,
    peer: Peer,
    local: Local,
    tailnet: Tailnet,
    ingress: Ingress,
    path: Option<ConnectPath>,
    lifetime: Lifetime,
}

impl<S: Service<http::Request<B>>, B> Service<http::Request<B>> for WithPeer<S> {
    type Response = S::Response;
    type Error = S::Error;
    type Future = S::Future;

    fn call(&self, mut request: http::Request<B>) -> Self::Future {
        let extensions = request.extensions_mut();
        extensions.insert(self.peer.clone());
        extensions.insert(self.local.clone());
        extensions.insert(self.tailnet);
        extensions.insert(self.ingress);
        if let Some(path) = self.path {
            extensions.insert(path);
        }
        extensions.insert(self.lifetime.clone());
        self.service.call(request)
    }
}

/// Serves one connection with `router` until it ends, it reaches
/// `lifetime`, or a stop, then lets it wind down within [`DRAIN_BUDGET`].
/// The tunnel's connections speak HTTP/2 as well, so a browser carries a
/// tab's pages, requests and sockets on one; plaintext listeners speak
/// HTTP/1.1 only, as browsers never speak HTTP/2 without TLS.
pub(crate) async fn serve_connection<I>(
    io: I,
    router: Router,
    peer: Peer,
    local: Option<SocketAddr>,
    ingress: Ingress,
    lifetime: Duration,
    stop: CancellationToken,
) where
    I: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
{
    let lifetime = Lifetime::starting_now(lifetime);
    let service = WithPeer {
        service: TowerToHyperService::new(router),
        tailnet: Tailnet::between(&peer, local.map(|local| local.ip())),
        peer,
        local: Local(local),
        ingress,
        path: None,
        lifetime: lifetime.clone(),
    };
    match ingress {
        Ingress::Direct => {
            let connection = http1::Builder::new()
                .serve_connection(io, service)
                .with_upgrades();
            drive(
                connection,
                |connection| connection.graceful_shutdown(),
                &lifetime,
                &stop,
            )
            .await;
        }
        Ingress::Connect => {
            let builder = connect_builder();
            let connection = builder.serve_connection_with_upgrades(io, service);
            drive(
                connection,
                |connection| connection.graceful_shutdown(),
                &lifetime,
                &stop,
            )
            .await;
        }
    }
}

/// HTTP/1.1 with a deadline for the head, and HTTP/2 with WebSockets over
/// extended `CONNECT`, bounded streams and headers, pings that find a peer
/// that is gone, and hyper's guards against streams reset in a flood.
fn connect_builder() -> AutoBuilder<TokioExecutor> {
    let mut builder = AutoBuilder::new(TokioExecutor::new());
    builder
        .http1()
        .timer(TokioTimer::new())
        .header_read_timeout(CONNECT_HEADER_TIMEOUT);
    builder
        .http2()
        .timer(TokioTimer::new())
        .enable_connect_protocol()
        .max_concurrent_streams(MAX_H2_STREAMS)
        .max_header_list_size(MAX_H2_HEADER_LIST_BYTES)
        .max_pending_accept_reset_streams(MAX_PENDING_ACCEPT_RESET_STREAMS)
        .max_local_error_reset_streams(MAX_LOCAL_ERROR_RESET_STREAMS)
        .keep_alive_interval(H2_PING_INTERVAL)
        .keep_alive_timeout(H2_PING_TIMEOUT);
    builder
}

/// Runs `connection` until it ends, or until `lifetime` ends or a stop
/// comes, when `shut_down` asks it to finish what it carries and take
/// nothing more: an HTTP/2 one sends GOAWAY, even while its sockets hold it.
/// Whatever it still carries once no request or socket holds it and the
/// drain budget passed, counted again from the last that let go, is
/// dropped, and a stop drops every socket an HTTP/2
/// connection carries once the budget passed.
async fn drive<C, E>(
    connection: C,
    shut_down: impl FnOnce(Pin<&mut C>),
    lifetime: &Lifetime,
    stop: &CancellationToken,
) where
    C: Future<Output = Result<(), E>>,
    E: Display,
{
    let mut connection = pin!(connection);
    let result = tokio::select! {
        result = connection.as_mut() => result,
        () = ending(lifetime, stop) => {
            shut_down(connection.as_mut());
            tokio::select! {
                result = connection => result,
                () = wound_down(lifetime, stop) => {
                    tracing::debug!("dropped a connection that did not wind down");
                    Ok(())
                }
            }
        }
    };
    if let Err(error) = result {
        tracing::debug!(%error, "connection ended with an error");
    }
}

/// Waits until the lifetime or a stop ends a connection.
pub(crate) async fn ending(lifetime: &Lifetime, stop: &CancellationToken) {
    tokio::select! {
        () = lifetime.ended() => {}
        () = stop.cancelled() => {}
    }
}

/// Waits until a connection asked to wind down may be dropped: no request
/// holds it and the drain budget passed since the last let go, or the
/// budget passed after a stop.
pub(crate) async fn wound_down(lifetime: &Lifetime, stop: &CancellationToken) {
    let stopped = async {
        stop.cancelled().await;
        time::sleep(DRAIN_BUDGET).await;
    };
    tokio::select! {
        () = lifetime.drained(DRAIN_BUDGET) => {}
        () = stopped => {}
    }
}

/// The bound listeners and what their accept loops need, moved onto the
/// server thread.
struct Serving {
    web: Pool<WebListener>,
    #[cfg(unix)]
    control: Option<Pool<OwnUser>>,
    claim: Option<Instance>,
    sockets: Arc<Sockets>,
    stop: CancellationToken,
}

impl Serving {
    /// Serves until a stop, then withdraws the record and drains, and hands
    /// back the claim for the caller to let go of once the sessions stopped.
    async fn run(self, router: Router) -> Option<Instance> {
        let Self {
            mut web,
            #[cfg(unix)]
            mut control,
            claim,
            sockets,
            stop,
        } = self;
        tokio::join!(web.serve(&router, &stop), async {
            #[cfg(unix)]
            if let Some(control) = &mut control {
                control.serve(&router, &stop).await;
            }
        });
        if let Some(instance) = &claim {
            instance.withdraw();
        }
        let drained = async {
            tokio::join!(web.drain(), sockets.drain(), async {
                #[cfg(unix)]
                if let Some(control) = control {
                    control.drain().await;
                }
            })
        };
        if time::timeout(DRAIN_BUDGET, drained).await.is_err() {
            tracing::warn!(budget = ?DRAIN_BUDGET, "dropped connections still open at stop");
        }
        claim
    }
}

/// Turns Nagle off on every connection the port accepts, so a keystroke's
/// echo and other small frames leave at once rather than wait for the ACK
/// of the frame before them.
fn web_listener(listener: TcpListener) -> WebListener {
    listener.tap_io(without_delay as fn(&mut TcpStream))
}

fn without_delay(stream: &mut TcpStream) {
    if let Err(error) = stream.set_nodelay(true) {
        tracing::debug!(%error, "a connection kept Nagle on");
    }
}

/// Serves this user's command line on `listener`, a socket a
/// [`instance::PrivateSocket`] bound, once a runtime runs.
#[cfg(unix)]
fn control_pool(listener: StdUnixListener) -> io::Result<Pool<OwnUser>> {
    Ok(Pool::new(
        OwnUser(UnixListener::from_std(listener)?),
        CONTROL_LIMITS,
    ))
}

/// A listener and the connection slots its clients share.
struct Pool<L> {
    listener: L,
    slots: Arc<Semaphore>,
    limits: Limits,
}

impl<L: Listener<Addr: Into<Peer>, Io: LocalAddr>> Pool<L> {
    fn new(listener: L, limits: Limits) -> Self {
        Self {
            listener,
            slots: Arc::new(Semaphore::new(limits.connections as usize)),
            limits,
        }
    }

    /// Takes a free slot before each accept, so a full pool leaves new
    /// connections in the listen backlog, until a stop is requested.
    async fn serve(&mut self, router: &Router, stop: &CancellationToken) {
        loop {
            let accepted = async {
                let slot = Arc::clone(&self.slots).acquire_owned().await.ok()?;
                let (stream, peer) = self.listener.accept().await;
                let local = stream.local();
                Some((stream, peer.into(), local, slot))
            };
            let (stream, peer, local, slot) = tokio::select! {
                () = stop.cancelled() => break,
                accepted = accepted => match accepted {
                    Some(accepted) => accepted,
                    None => break,
                },
            };
            let connection = serve_connection(
                TokioIo::new(stream),
                router.clone(),
                peer,
                local,
                Ingress::Direct,
                self.limits.lifetime,
                stop.clone(),
            );
            tokio::spawn(async move {
                connection.await;
                drop(slot);
            });
        }
    }

    /// Closes the listener and waits until its last connection has ended.
    async fn drain(self) {
        drop(self.listener);
        let _all_free = self.slots.acquire_many(self.limits.connections).await;
    }
}

#[cfg(unix)]
struct StopSignals {
    interrupt: Signal,
    terminate: Signal,
    /// None under `nohup`, which asks for the server to outlive its terminal.
    hangup: Option<Signal>,
}

#[cfg(unix)]
impl StopSignals {
    fn register() -> io::Result<Self> {
        Ok(Self {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
            hangup: (!ignored(libc::SIGHUP)?)
                .then(|| signal(SignalKind::hangup()))
                .transpose()?,
        })
    }
}

#[cfg(unix)]
impl StopRequests for StopSignals {
    async fn recv(&mut self) -> StopSignal {
        let Self {
            interrupt,
            terminate,
            hangup,
        } = self;
        let hangup = async {
            match hangup {
                Some(hangup) => hangup.recv().await,
                None => future::pending().await,
            }
        };
        tokio::select! {
            _ = interrupt.recv() => StopSignal::Interrupt,
            _ = terminate.recv() => StopSignal::Terminate,
            _ = hangup => StopSignal::Hangup,
        }
    }
}

/// Whether this process started with `signal` ignored. Listening for it would
/// undo that.
#[cfg(unix)]
fn ignored(signal: libc::c_int) -> io::Result<bool> {
    Ok(action(signal)?.sa_sigaction == libc::SIG_IGN)
}

#[cfg(unix)]
fn action(signal: libc::c_int) -> io::Result<libc::sigaction> {
    let mut action = MaybeUninit::<libc::sigaction>::zeroed();
    // SAFETY: with no new action, sigaction only writes the current one to `action`.
    if unsafe { libc::sigaction(signal, ptr::null(), action.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `action` started zeroed, a valid `sigaction`, and sigaction
    // wrote the current action over it, leaving any field it skips zero.
    Ok(unsafe { action.assume_init() })
}

/// Has this process reap its own children again when it started with
/// `SIGCHLD` ignored or `SA_NOCLDWAIT` set, which have the kernel reap them:
/// the group ID of a worktree git the server still tracks could then name
/// another group. An ignored `SIGCHLD` gets its default action, and a
/// handler stays, without `SA_NOCLDWAIT`.
#[cfg(unix)]
fn reap_own_children() -> io::Result<()> {
    let mut reaping = action(libc::SIGCHLD)?;
    if reaping.sa_sigaction != libc::SIG_IGN && reaping.sa_flags & libc::SA_NOCLDWAIT == 0 {
        return Ok(());
    }
    if reaping.sa_sigaction == libc::SIG_IGN {
        reaping.sa_sigaction = libc::SIG_DFL;
    }
    reaping.sa_flags &= !libc::SA_NOCLDWAIT;
    // SAFETY: sigaction only installs `reaping`, the current action changed
    // as above, writing nothing back.
    if unsafe { libc::sigaction(libc::SIGCHLD, &raw const reaping, ptr::null_mut()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(windows)]
struct StopSignals {
    ctrl_c: CtrlC,
    close: CtrlClose,
}

#[cfg(windows)]
impl StopSignals {
    fn register() -> io::Result<Self> {
        Ok(Self {
            ctrl_c: ctrl_c()?,
            close: ctrl_close()?,
        })
    }
}

#[cfg(windows)]
impl StopRequests for StopSignals {
    async fn recv(&mut self) -> StopSignal {
        tokio::select! {
            _ = self.ctrl_c.recv() => StopSignal::CtrlC,
            _ = self.close.recv() => StopSignal::ConsoleClosed,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;
    #[cfg(unix)]
    use std::env;
    use std::future;
    use std::io::Write;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpStream};
    use std::sync::mpsc;

    use axum::Extension;
    use axum::body::{Body, to_bytes};
    use axum::extract::Request;
    use axum::response::{IntoResponse, Response};
    use axum::routing::get;
    #[cfg(unix)]
    use caudra_terminal_host::bounded_process;
    use futures_util::{SinkExt, StreamExt, stream};
    use http::Method;
    use http::header::SEC_WEBSOCKET_VERSION;
    use hyper::body::Incoming;
    use hyper::client::conn::http1;
    use hyper::client::conn::http2::{self, SendRequest};
    use hyper::ext::Protocol;
    use hyper::upgrade::Upgraded;
    use test_case::test_case;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
    use tokio::task::JoinHandle;
    use tokio_tungstenite::WebSocketStream;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::protocol::Role;

    use super::*;
    use crate::auth::LoginCode;
    use crate::lifetime::Hold;
    use crate::test_server::{TestServer, UNFINISHED_BODY};
    use crate::websocket::{self, WEBSOCKET};

    const HELD_CONNECTIONS: u32 = 2;
    const PARTIAL_CONNECT_HEADERS: &[u8] = b"GET / HTTP/1.1\r\nHost: incomplete";
    const CONNECT_TIMEOUT_RESPONSE: &[u8] = b"HTTP/1.1 408 Request Timeout\r\n";
    const CONNECT_TEST_BUFFER: usize = 1024;
    const CONNECT_TEST_PORT: u16 = 1;
    const CONNECT_TEST_MARGIN: Duration = Duration::from_secs(1);
    const H2_TEST_BUFFER: usize = 1024 * 1024;
    const H2_PAGE_URL: &str = "http://localhost/";
    const H2_SOCKET_URL: &str = "http://localhost/socket";
    const H2_SOCKET_PATH: &str = "/socket";
    const OVERSIZED_FIELD: &str = "x-oversized";
    const WEBSOCKET_VERSION: &str = "13";
    const SOCKETS_PER_CONNECTION: usize = 2;
    const ECHOED: &str = "echoed";
    const SOCKET_DROPPED: &str = "a socket ended while it held its connection open";
    const SOCKET_OUTLIVED_STOP: &str = "a socket outlived the stop and the drain budget";
    const STREAM_AFTER_GOAWAY: &str =
        "a connection held by its sockets took a stream past its lifetime";
    const FIRST_CHUNK: &str = "event: info\n\n";
    const LAST_CHUNK: &str = "event: renew\n\n";
    const BEFORE_THE_LAST_CHUNK: Duration = Duration::from_millis(10);
    const ANSWER_CUT_SHORT: &str = "the connection dropped before its answer was written out";
    const NEVER_CLOSED: &str = "the connection outlived the answer it was held for";

    const PAIR_URL: &str = "http://192.168.1.20:22837/#code=Vb2";
    const OTHER_PAIR_URL: &str = "http://100.64.0.2:22837/#code=Vb2";
    const PAIR_ADDRESS: &str = "192.168.1.20:22837";
    const OTHER_PAIR_ADDRESS: &str = "100.64.0.2:22837";
    const TAILSCALE: &str = "tailscale0";
    const LAN: &str = "wlan0";
    const SHORT_LIFETIME: Duration = Duration::from_millis(500);
    const HELD_FOR: Duration = Duration::from_secs(3600);
    const ONE_SLOT: u32 = 1;
    const WHILE_HELD: Duration = Duration::from_millis(200);
    const HEARD_WITHIN: Duration = Duration::from_secs(30);
    #[cfg(unix)]
    const STOP_REQUEST: StopSignal = StopSignal::Interrupt;
    #[cfg(windows)]
    const STOP_REQUEST: StopSignal = StopSignal::CtrlC;
    const ANSWERED_EARLY: &str = "answered while every slot was held";
    const UNFINISHED_HEAD: &str = "GET / HTTP/1.1\r\nhost: 127.0.0.1\r\n";
    const UNREAD_REQUEST: &str = "GET /placeholder.js HTTP/1.1\r\nhost: 127.0.0.1\r\n\r\n";
    /// How the process [`server_reaping_process`] runs in starts with
    /// `SIGCHLD` set.
    #[cfg(unix)]
    const SIGCHLD_VAR: &str = "CAUDRA_TEST_SIGCHLD";
    #[cfg(unix)]
    const IGNORED: &str = "ignored";
    #[cfg(unix)]
    const NO_CHILD_WAIT: &str = "no-child-wait";
    /// `SA_NOCLDWAIT` set on a handler.
    #[cfg(unix)]
    const HANDLED: &str = "handled";
    #[cfg(unix)]
    const HANDLER_DROPPED: &str = "the server dropped the SIGCHLD handler it started with";
    #[cfg(unix)]
    const REAPING_TEST: &str = "tests::server_reaping_process";
    #[cfg(unix)]
    const RAN_ALONE: &str = "test result: ok. 1 passed";
    #[cfg(unix)]
    const SUCCEEDS: &str = "true";

    const NO_IPV6_SKIP: &str = "skipped: this host has no IPv6";
    const MAPPED_PEER: &str = "[::ffff:192.0.2.7]:5000";
    const IPV4_PEER: &str = "192.0.2.7:5000";
    const IPV6_PEER: &str = "[2001:db8::7]:5000";
    const TAILNET_PEER: &str = "100.101.102.103:5000";
    const TAILNET_LOCAL: &str = "100.64.0.2";
    const TAILNET_MAPPED_LOCAL: &str = "::ffff:100.64.0.2";
    const TAILNET_V6_PEER: &str = "[fd7a:115c:a1e0::7]:5000";
    const TAILNET_V6_LOCAL: &str = "fd7a:115c:a1e0::2";
    const LAN_LOCAL: &str = "192.0.2.1";
    const LOOPBACK_PEER: &str = "127.0.0.1:5000";
    const LOOPBACK_LOCAL: &str = "127.0.0.1";
    const NO_OWN_LINK: &str = "no link for this machine after the ready line";
    const NO_PAIR_LINK: &str = "no pair link for an address another device reaches";
    const SHARED_CODE: &str = "the pair links share the code of this machine's link";
    /// What Winsock answers for an address family the host does not have.
    #[cfg(windows)]
    const ADDRESS_FAMILY_UNSUPPORTED: i32 = 10047;
    #[cfg(unix)]
    const ADDRESS_FAMILY_UNSUPPORTED: i32 = libc::EAFNOSUPPORT;

    #[test_case(Ingress::Connect, true ; "connect_headers_expire")]
    #[test_case(Ingress::Direct, false ; "direct_ingress_unchanged")]
    #[tokio::test(start_paused = true)]
    async fn connect_half_sent_headers_release_the_stream(ingress: Ingress, expires: bool) {
        let (mut client, server) = tokio::io::duplex(CONNECT_TEST_BUFFER);
        let task = tokio::spawn(serve_connection(
            TokioIo::new(server),
            Router::new(),
            Peer::from(SocketAddr::from((Ipv4Addr::LOCALHOST, CONNECT_TEST_PORT))),
            None,
            ingress,
            SERVE_LIMITS.lifetime,
            CancellationToken::new(),
        ));
        client.write_all(PARTIAL_CONNECT_HEADERS).await.unwrap();
        tokio::task::yield_now().await;
        time::advance(CONNECT_HEADER_TIMEOUT + CONNECT_TEST_MARGIN).await;
        tokio::task::yield_now().await;
        if expires {
            time::timeout(CONNECT_TEST_MARGIN, task)
                .await
                .unwrap()
                .unwrap();
            let mut response = Vec::new();
            client.read_to_end(&mut response).await.unwrap();
            assert!(response.is_empty() || response.starts_with(CONNECT_TIMEOUT_RESPONSE));
        } else {
            assert!(!task.is_finished());
            task.abort();
        }
    }

    /// Echoes what a socket on the connection says, until the page ends it.
    async fn echo_socket(mut request: Request) -> Response {
        let opening = match websocket::opening(&request) {
            Ok(opening) => opening,
            Err(refusal) => return refusal.into_response(),
        };
        let (response, upgrading) = opening.accept(&mut request, None);
        tokio::spawn(async move {
            let Ok(socket) = upgrading.opened().await else {
                return;
            };
            let mut socket = WebSocketStream::from_raw_socket(socket, Role::Server, None).await;
            while let Some(Ok(message)) = socket.next().await {
                if message.is_text() && socket.send(message).await.is_err() {
                    return;
                }
            }
        });
        response
    }

    /// One connection served with `router` as `ingress` for `lifetime`, and
    /// its client's end.
    fn served_with(
        router: Router,
        ingress: Ingress,
        lifetime: Duration,
        stop: &CancellationToken,
    ) -> (DuplexStream, JoinHandle<()>) {
        let (client, server): (DuplexStream, DuplexStream) = tokio::io::duplex(H2_TEST_BUFFER);
        let served = tokio::spawn(serve_connection(
            TokioIo::new(server),
            router,
            Peer::from(SocketAddr::from((Ipv4Addr::LOCALHOST, CONNECT_TEST_PORT))),
            None,
            ingress,
            lifetime,
            stop.clone(),
        ));
        (client, served)
    }

    /// One connection served as `ingress` for `lifetime`, and an HTTP/2
    /// client on its other end.
    async fn http2_to(
        ingress: Ingress,
        lifetime: Duration,
        stop: &CancellationToken,
    ) -> (SendRequest<Body>, JoinHandle<()>) {
        let router = Router::new()
            .route(H2_SOCKET_PATH, websocket::route(echo_socket))
            .fallback(get(|| async { StatusCode::OK }));
        let (client, served) = served_with(router, ingress, lifetime, stop);
        let (sender, connection) = http2::handshake(TokioExecutor::new(), TokioIo::new(client))
            .await
            .unwrap();
        tokio::spawn(connection);
        (sender, served)
    }

    /// The answer to a page asked for over `client`: HTTP/1.1 on a plaintext
    /// listener, HTTP/2 on the tunnel's.
    async fn asked_on(ingress: Ingress, client: DuplexStream) -> http::Response<Incoming> {
        let io = TokioIo::new(client);
        match ingress {
            Ingress::Direct => {
                let (mut sender, connection) = http1::handshake(io).await.unwrap();
                tokio::spawn(connection);
                sender.send_request(page(false)).await.unwrap()
            }
            Ingress::Connect => {
                let (mut sender, connection) =
                    http2::handshake(TokioExecutor::new(), io).await.unwrap();
                tokio::spawn(connection);
                sender.send_request(page(false)).await.unwrap()
            }
        }
    }

    /// An event stream at its age lets go of its connection as it queues
    /// its last event, before hyper writes it and the end of the answer, so
    /// a connection past its lifetime still sends them.
    #[test_case(Ingress::Direct ; "http1")]
    #[test_case(Ingress::Connect ; "http2")]
    #[tokio::test(start_paused = true)]
    async fn an_answer_whose_hold_lets_go_before_it_is_written_reaches_its_end(ingress: Ingress) {
        let (handed, mut held) = unbounded_channel();
        let router =
            Router::new().fallback(get(move |Extension(lifetime): Extension<Lifetime>| {
                let handed = handed.clone();
                async move {
                    let (chunks, written) = unbounded_channel::<&'static str>();
                    handed.send((lifetime.hold_open(), chunks)).unwrap();
                    Body::from_stream(stream::unfold(written, |mut written| async move {
                        let chunk = written.recv().await?;
                        Some((Ok::<_, Infallible>(chunk), written))
                    }))
                }
            }));
        let stop = CancellationToken::new();
        let (client, served) = served_with(router, ingress, SHORT_LIFETIME, &stop);
        let answer = asked_on(ingress, client).await;
        let (hold, chunks): (Hold, _) = held.recv().await.unwrap();
        chunks.send(FIRST_CHUNK).unwrap();
        time::sleep(SHORT_LIFETIME + DRAIN_BUDGET + CONNECT_TEST_MARGIN).await;

        drop(hold);
        time::sleep(BEFORE_THE_LAST_CHUNK).await;
        chunks.send(LAST_CHUNK).expect(ANSWER_CUT_SHORT);
        drop(chunks);

        let body = to_bytes(Body::new(answer.into_body()), usize::MAX)
            .await
            .expect(ANSWER_CUT_SHORT);
        assert_eq!(body, format!("{FIRST_CHUNK}{LAST_CHUNK}"));
        time::timeout(DRAIN_BUDGET, served)
            .await
            .expect(NEVER_CLOSED)
            .unwrap();
    }

    fn page(oversized: bool) -> http::Request<Body> {
        let mut page = http::Request::get(H2_PAGE_URL);
        if oversized {
            page = page.header(
                OVERSIZED_FIELD,
                "a".repeat(MAX_H2_HEADER_LIST_BYTES as usize),
            );
        }
        page.body(Body::empty()).unwrap()
    }

    /// Plaintext listeners speak HTTP/1.1 only; the tunnel's TLS
    /// connections speak HTTP/2 too, with bounded headers.
    #[test_case(Ingress::Connect, false, true ; "connect_ingress")]
    #[test_case(Ingress::Direct, false, false ; "direct_ingress")]
    #[test_case(Ingress::Connect, true, false ; "headers_past_the_bound")]
    #[tokio::test]
    async fn http2_reaches_only_the_tunnels_connections(
        ingress: Ingress,
        oversized: bool,
        answered: bool,
    ) {
        let stop = CancellationToken::new();
        let (mut sender, _served) = http2_to(ingress, SERVE_LIMITS.lifetime, &stop).await;

        let status = sender
            .send_request(page(oversized))
            .await
            .map(|reply| reply.status());

        assert_eq!(
            status.is_ok_and(|status| status == StatusCode::OK),
            answered
        );
    }

    /// Opens a socket on the HTTP/2 connection `sender` holds, once the
    /// server's settings allow it.
    async fn open_socket(sender: &mut SendRequest<Body>) -> WebSocketStream<TokioIo<Upgraded>> {
        sender.send_request(page(false)).await.unwrap();
        let opening = http::Request::builder()
            .method(Method::CONNECT)
            .uri(H2_SOCKET_URL)
            .extension(Protocol::from_static(WEBSOCKET))
            .header(SEC_WEBSOCKET_VERSION, WEBSOCKET_VERSION)
            .body(Body::empty())
            .unwrap();
        let opened = sender.send_request(opening).await.unwrap();
        assert_eq!(opened.status(), StatusCode::OK);
        let upgraded = hyper::upgrade::on(opened).await.unwrap();
        WebSocketStream::from_raw_socket(TokioIo::new(upgraded), Role::Client, None).await
    }

    /// An HTTP/2 connection carries its sockets, so they hold it open past
    /// its lifetime, though it sends GOAWAY then and takes no new stream,
    /// and a stop drops them with it once the drain budget passed.
    #[test_case(false ; "past_the_lifetime")]
    #[test_case(true ; "at_a_stop")]
    #[tokio::test(start_paused = true)]
    async fn http2_sockets_live_and_end_with_their_connection(stopped: bool) {
        let stop = CancellationToken::new();
        let (mut sender, served) = http2_to(Ingress::Connect, SHORT_LIFETIME, &stop).await;
        let mut sockets = Vec::new();
        for _ in 0..SOCKETS_PER_CONNECTION {
            sockets.push(open_socket(&mut sender).await);
        }

        if stopped {
            stop.cancel();
            time::timeout(DRAIN_BUDGET + CONNECT_TEST_MARGIN, served)
                .await
                .unwrap()
                .unwrap();
        } else {
            time::advance(SHORT_LIFETIME + DRAIN_BUDGET + CONNECT_TEST_MARGIN).await;
            assert!(
                sender.send_request(page(false)).await.is_err(),
                "{STREAM_AFTER_GOAWAY}"
            );
            assert!(!served.is_finished(), "{SOCKET_DROPPED}");
        }

        for socket in &mut sockets {
            let echoed = async {
                socket.send(Message::text(ECHOED)).await.ok()?;
                socket.next().await?.ok()
            };
            if stopped {
                assert!(echoed.await.is_none(), "{SOCKET_OUTLIVED_STOP}");
            } else {
                assert_eq!(
                    echoed.await,
                    Some(Message::text(ECHOED)),
                    "{SOCKET_DROPPED}"
                );
            }
        }
    }

    /// Whether IPv6 is off on this host: unsupported, or with no address to
    /// bind.
    fn no_ipv6(error: &io::Error) -> bool {
        error.kind() == io::ErrorKind::AddrNotAvailable
            || error.raw_os_error() == Some(ADDRESS_FAMILY_UNSUPPORTED)
    }

    enum Holder {
        UnfinishedHead,
        UnfinishedBody,
        NeverReads,
    }

    fn hold(addr: SocketAddr, holder: &Holder) -> TcpStream {
        let mut stream = TcpStream::connect(addr).unwrap();
        match holder {
            Holder::UnfinishedHead => stream.write_all(UNFINISHED_HEAD.as_bytes()).unwrap(),
            Holder::UnfinishedBody => stream.write_all(UNFINISHED_BODY.as_bytes()).unwrap(),
            Holder::NeverReads => {
                let mut writer = stream.try_clone().unwrap();
                thread::spawn(move || while writer.write_all(UNREAD_REQUEST.as_bytes()).is_ok() {});
            }
        }
        stream
    }

    #[test_case(Ipv6Addr::UNSPECIFIED.into(), true ; "ipv6_wildcard")]
    #[test_case(Ipv4Addr::UNSPECIFIED.into(), false ; "ipv4_wildcard")]
    #[test_case(Ipv6Addr::LOCALHOST.into(), false ; "ipv6_loopback")]
    fn only_the_ipv6_wildcard_takes_both_families(ip: IpAddr, dual_stack: bool) {
        let (listener, listened) = match listen(SocketAddr::new(ip, 0)) {
            Err(error) if ip.is_ipv6() && no_ipv6(&error) => {
                eprintln!("{NO_IPV6_SKIP}: {error}");
                return;
            }
            listening => listening.unwrap(),
        };

        assert_eq!(listened, dual_stack);
        if dual_stack {
            let port = listener.local_addr().unwrap().port();
            TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        }
    }

    #[test_case(io::Error::from_raw_os_error(ADDRESS_FAMILY_UNSUPPORTED), true ; "no_ipv6_support")]
    #[test_case(io::ErrorKind::AddrNotAvailable.into(), true ; "no_ipv6_address")]
    #[test_case(io::ErrorKind::AddrInUse.into(), false ; "port_in_use")]
    #[test_case(io::ErrorKind::PermissionDenied.into(), false ; "not_permitted")]
    fn only_a_host_without_ipv6_skips_the_ipv6_cases(error: io::Error, skipped: bool) {
        assert_eq!(no_ipv6(&error), skipped);
    }

    #[test_case(MAPPED_PEER, IPV4_PEER ; "ipv4_mapped_on_the_ipv6_wildcard")]
    #[test_case(IPV4_PEER, IPV4_PEER ; "ipv4")]
    #[test_case(IPV6_PEER, IPV6_PEER ; "ipv6")]
    fn peer_shows_in_its_own_family(addr: &str, shown: &str) {
        let peer = Peer::from(addr.parse::<SocketAddr>().unwrap());

        assert_eq!(peer.to_string(), shown);
    }

    #[test_case(TAILNET_PEER, Some(TAILNET_LOCAL), true ; "both_on_the_tailnet")]
    #[test_case(TAILNET_V6_PEER, Some(TAILNET_V6_LOCAL), true ; "both_on_the_ipv6_tailnet")]
    #[test_case(TAILNET_PEER, Some(TAILNET_MAPPED_LOCAL), true ; "mapped_local_on_the_tailnet")]
    #[test_case(IPV4_PEER, Some(TAILNET_LOCAL), false ; "peer_off_the_tailnet")]
    #[test_case(TAILNET_PEER, Some(LAN_LOCAL), false ; "local_off_the_tailnet")]
    #[test_case(TAILNET_PEER, None, false ; "no_local_address")]
    #[test_case(LOOPBACK_PEER, Some(LOOPBACK_LOCAL), false ; "loopback")]
    fn only_a_connection_between_tailnet_addresses_is_on_the_tailnet(
        peer: &str,
        local: Option<&str>,
        tailnet: bool,
    ) {
        let peer = Peer::from(peer.parse::<SocketAddr>().unwrap());
        let local = local.map(|local| local.parse::<IpAddr>().unwrap());

        assert_eq!(Tailnet::between(&peer, local).0, tailnet);
    }

    #[test]
    fn full_pool_keeps_the_next_connection_waiting_until_a_slot_frees() {
        let server = &TestServer::start_with(Limits {
            lifetime: HELD_FOR,
            connections: ONE_SLOT,
        });
        let held = TcpStream::connect(server.server.url().addr()).unwrap();
        let (answered, answer) = mpsc::channel();

        thread::scope(|scope| {
            scope.spawn(move || {
                let reply = server.send(Method::GET, routes::INFO_PATH, |request| {
                    request.bearer_auth(server.server.secret().expose())
                });
                answered.send(reply.status).unwrap();
            });
            assert!(answer.recv_timeout(WHILE_HELD).is_err(), "{ANSWERED_EARLY}");

            drop(held);

            assert_eq!(answer.recv().unwrap(), StatusCode::OK);
        });
    }

    #[test_case(Holder::UnfinishedHead ; "head_never_finished")]
    #[test_case(Holder::UnfinishedBody ; "body_never_finished")]
    #[test_case(Holder::NeverReads ; "replies_never_read")]
    fn connections_that_never_end_free_their_slots(holder: Holder) {
        let server = TestServer::start_with(Limits {
            lifetime: SHORT_LIFETIME,
            connections: HELD_CONNECTIONS,
        });
        let addr = server.server.url().addr();
        let _held: Vec<TcpStream> = (0..HELD_CONNECTIONS).map(|_| hold(addr, &holder)).collect();

        let reply = server.send(Method::GET, routes::INFO_PATH, |request| {
            request.bearer_auth(server.server.secret().expose())
        });

        assert_eq!(reply.status, StatusCode::OK);
    }

    impl StopRequests for UnboundedReceiver<StopSignal> {
        async fn recv(&mut self) -> StopSignal {
            match UnboundedReceiver::recv(self).await {
                Some(request) => request,
                None => future::pending().await,
            }
        }
    }

    /// The cause is the signal that stopped the server, and none when a
    /// stop asked for another way, as `--replace` does, came first.
    #[test_case(false, Some(STOP_REQUEST) ; "signal_stops_the_server")]
    #[test_case(true, None ; "signal_after_another_stop")]
    fn the_stop_cause_is_the_signal_that_stopped_the_server(
        stopped_before: bool,
        expected: Option<StopSignal>,
    ) {
        let runtime = Builder::new_current_thread().build().unwrap();
        let stop = CancellationToken::new();
        if stopped_before {
            stop.cancel();
        }
        let cause = StopCause::default();
        let (request, requests) = unbounded_channel();
        let hearing = runtime.spawn(hear_stop_requests(
            requests,
            stop,
            Arc::default(),
            cause.clone(),
        ));

        request.send(STOP_REQUEST).unwrap();
        request.send(STOP_REQUEST).unwrap();
        runtime.block_on(hearing).unwrap();

        assert_eq!(cause.signal(), expected);
    }

    /// The first stop request stops the server and leaves its wait for the
    /// worktree changes to run; the next ends that wait at once, and the
    /// stop counts as unclean.
    #[test]
    fn a_second_stop_request_ends_the_wait_for_worktree_changes() {
        let runtime = Builder::new_current_thread().build().unwrap();
        let changing = Arc::new(Changing::default());
        let _change = changing.start();
        let stop = CancellationToken::new();
        let (request, requests) = unbounded_channel();
        let hearing = runtime.spawn(hear_stop_requests(
            requests,
            stop.clone(),
            Arc::clone(&changing),
            StopCause::default(),
        ));
        let (finished, finishing) = mpsc::channel();

        request.send(STOP_REQUEST).unwrap();
        runtime.block_on(stop.cancelled());
        thread::spawn(move || {
            let _ = finished.send(finish_worktree_changes(&changing));
        });
        let waited = finishing.recv_timeout(WHILE_HELD);
        request.send(STOP_REQUEST).unwrap();
        runtime.block_on(hearing).unwrap();
        let ended = finishing.recv_timeout(HEARD_WITHIN);

        assert!(
            matches!(waited, Err(RecvTimeoutError::Timeout)),
            "{waited:?}"
        );
        assert!(
            matches!(ended, Ok(Err(ServeError::ChangesUnfinished))),
            "{ended:?}"
        );
    }

    #[test]
    fn the_web_port_accepts_connections_without_nagle() {
        let runtime = Builder::new_current_thread().enable_io().build().unwrap();
        let (stream, _) = runtime.block_on(async {
            let mut listener =
                web_listener(TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap());
            let address = listener.local_addr().unwrap();
            let _client = TcpStream::connect(address).unwrap();
            listener.accept().await
        });

        assert!(stream.nodelay().unwrap());
    }

    /// Starts a server in a process whose `SIGCHLD` the environment set,
    /// and checks it can then wait for a child of its own, when a test runs
    /// it as a process of its own. A no-op otherwise.
    #[cfg(unix)]
    #[test]
    fn server_reaping_process() {
        let Some(sigchld) = env::var_os(SIGCHLD_VAR) else {
            return;
        };
        // SAFETY: all zeroes is the default action, with no flags and no
        // signal blocked while it runs.
        let mut set = unsafe { MaybeUninit::<libc::sigaction>::zeroed().assume_init() };
        if sigchld == IGNORED {
            set.sa_sigaction = libc::SIG_IGN;
        } else {
            set.sa_flags = libc::SA_NOCLDWAIT;
        }
        if sigchld == HANDLED {
            set.sa_sigaction = heard as extern "C" fn(libc::c_int) as libc::sighandler_t;
        }
        // SAFETY: this process is the test's own, and sigaction only installs
        // `set`.
        let installed = unsafe { libc::sigaction(libc::SIGCHLD, &raw const set, ptr::null_mut()) };
        assert_eq!(installed, 0);

        let _server = TestServer::start();

        let waited = process::Command::new(SUCCEEDS).status();
        let kept = action(libc::SIGCHLD).unwrap().sa_sigaction;
        assert!(waited.is_ok(), "{waited:?}");
        if sigchld == HANDLED {
            assert_eq!(kept, set.sa_sigaction, "{HANDLER_DROPPED}");
        }
    }

    #[cfg(unix)]
    extern "C" fn heard(_: libc::c_int) {}

    /// A server started with `SIGCHLD` ignored, or with the kernel told to
    /// reap its children, waits for its children itself again, keeping a
    /// handler it was started with.
    #[cfg(unix)]
    #[test_case(IGNORED ; "ignored")]
    #[test_case(NO_CHILD_WAIT ; "no_child_wait")]
    #[test_case(HANDLED ; "handled")]
    fn a_server_reaps_its_own_children_however_it_started(sigchld: &str) {
        let child = bounded_process::run(
            process::Command::new(env::current_exe().unwrap())
                .args(["--exact", REAPING_TEST, "--nocapture"])
                .env(SIGCHLD_VAR, sigchld),
            HEARD_WITHIN,
        )
        .unwrap();

        let said = String::from_utf8_lossy(&child.stdout);
        assert!(
            child.status.success() && said.contains(RAN_ALONE),
            "{said}{}",
            String::from_utf8_lossy(&child.stderr)
        );
    }

    fn choices() -> Vec<PairChoice> {
        vec![
            PairChoice {
                interface: TAILSCALE.to_owned(),
                address: OTHER_PAIR_ADDRESS.parse().unwrap(),
                url: OTHER_PAIR_URL.to_owned(),
            },
            PairChoice {
                interface: LAN.to_owned(),
                address: PAIR_ADDRESS.parse().unwrap(),
                url: PAIR_URL.to_owned(),
            },
        ]
    }

    /// A started server prints its own link after the ready line, and on a
    /// wildcard, a labelled link for each interface but loopback, which its
    /// own link covers, with a code of their own that works too.
    #[test_case(Ipv4Addr::LOCALHOST.into() ; "loopback_bind")]
    #[test_case(Ipv4Addr::UNSPECIFIED.into() ; "wildcard_bind")]
    fn ready_screen_adds_a_pair_link_for_each_interface_but_loopback(ip: IpAddr) {
        let server = TestServer::start_bound(ip);
        let url = server.server.url();

        let ready = server.server.ready_screen(Look::Plain).unwrap().render();

        let mut lines = ready.lines();
        assert_eq!(lines.next(), Some(READY_LINE));
        let own = lines.next().and_then(|line| line.split_whitespace().last());
        let (own_url, own_code) = own
            .and_then(|own| own.split_once(LOGIN_FRAGMENT))
            .expect(NO_OWN_LINK);
        assert_eq!(own_url, url.to_string());
        let pair: Vec<&str> = lines.collect();
        let others: Vec<PairInterface> =
            pair_interfaces(SocketAddr::new(ip, url.addr().port()), false)
                .into_iter()
                .filter(|interface| !interface.address.ip().is_loopback())
                .collect();
        if others.is_empty() {
            assert!(pair.is_empty(), "{ready}");
        } else {
            let (_, pair_code) = pair
                .get(1)
                .and_then(|link| link.split_once(LOGIN_FRAGMENT))
                .expect(NO_PAIR_LINK);
            assert_ne!(pair_code, own_code, "{SHARED_CODE}");
            assert_eq!(server.redeem(pair_code).status, StatusCode::OK);
            let code = LoginCode::try_from(pair_code.to_owned()).unwrap();
            for choice in code.pair_choices(&others, None) {
                assert!(
                    pair.iter()
                        .any(|line| line.trim_start().starts_with(&choice.interface)
                            && line.ends_with(&choice.url)),
                    "{ready}"
                );
            }
        }
        assert_eq!(server.redeem(own_code).status, StatusCode::OK);
    }

    #[test]
    fn pair_lines_label_each_link_with_its_interface() {
        let printed = pair_lines(&choices());

        let expected = [
            PAIR_LINE.to_owned(),
            format!("{TAILSCALE}: {OTHER_PAIR_URL}"),
            format!("{LAN}: {PAIR_URL}"),
        ];
        assert_eq!(printed, expected.join("\n"));
    }

    #[test]
    fn pair_screen_shows_one_code_and_numbers_every_interface() {
        let printed = pair_screen(&choices(), 1, true);

        let expected = [
            PAIR_SCREEN_LINE.to_owned(),
            format!("{LAN} (192.168.1.20): {PAIR_URL}"),
            qr::terminal(PAIR_URL).unwrap(),
            "  1) tailscale0  100.64.0.2".to_owned(),
            "* 2) wlan0       192.168.1.20".to_owned(),
            PAIR_PROMPT.to_owned(),
        ];
        assert_eq!(printed, expected.join("\n"));
    }

    #[test]
    fn pair_screen_without_choices_ends_with_the_code() {
        let printed = pair_screen(&choices(), 0, false);

        let expected = [
            PAIR_SCREEN_LINE.to_owned(),
            format!("{TAILSCALE} (100.64.0.2): {OTHER_PAIR_URL}"),
            qr::terminal(OTHER_PAIR_URL).unwrap(),
        ];
        assert_eq!(printed, expected.join("\n"));
    }
}
