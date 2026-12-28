//! What a session's `computer` calls send `caudra serve` and what it answers, kept here so the
//! agent speaks it without linking the computers' runtime.

use std::collections::BTreeMap;
use std::ops::Not;

use caudra_browser::codrive::{RunControl, RunEvent};
use caudra_config::computers::ComputerNetwork;
use caudra_config::spaces::CallerSpace;
use caudra_storage::id::ComputerId;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use workcell_shell::RenderedStream;

/// Raised whenever a request or a reply changes shape.
pub const PROTOCOL_VERSION: u32 = 19;
const SHA256_HEX: usize = 64;
/// How a transfer plan names a firewall that follows the target's copy of a hub profile.
const HUB_PROFILE_BINDING: &str = "hub_profile";
/// Where a terminal posts an [`AgentCall`], with the server's secret, below the prefix of the
/// server's own node.
pub const AGENT_PATH: &str = "/computers/agent";
/// The largest file `write`, `upload` and `download` move.
pub const MAX_FILE_BYTES: usize = 16 * 1024 * 1024;
/// The largest call is an upload of the largest file in base64; the rest fits in the headroom.
pub const MAX_CALL_BYTES: usize = MAX_FILE_BYTES.div_ceil(3) * 4 + CALL_HEADROOM_BYTES;
const CALL_HEADROOM_BYTES: usize = 64 * 1024;
/// The bytes of a file one `read` answers when the call names no `length`.
pub const DEFAULT_READ_BYTES: usize = 256 * 1024;
/// The most one `read` answers: a page of control characters, each escaped to six bytes in JSON,
/// still fits the 8 MiB a `code` call may return.
pub const MAX_READ_BYTES: usize = 1024 * 1024;
/// The most terminal output one `since` answers, its newest bytes.
pub const MAX_SINCE_BYTES: usize = 256 * 1024;
/// The most a `send` types at once, as much as one page's input message holds.
pub const MAX_KEYS_BYTES: usize = 64 * 1024;
/// How long an `exec` runs when the call names no `timeout_sec`, as the shell tool's default.
pub const DEFAULT_EXEC_TIMEOUT_SECS: u64 = 120;
pub const MIN_EXEC_TIMEOUT_SECS: u64 = 1;
pub const MAX_EXEC_TIMEOUT_SECS: u64 = 600;
/// The most text one `clipboard` call sets or answers.
pub const MAX_CLIPBOARD_BYTES: usize = 64 * 1024;
/// How long a `wait_for` waits when the call names no `timeout_sec`.
pub const DEFAULT_WAIT_SECS: u64 = 10;
pub const MIN_WAIT_SECS: u64 = 1;
pub const MAX_WAIT_SECS: u64 = 60;
/// Why the server refuses an agent's input while the user holds the run on the desktop paused.
pub const RUN_PAUSED: &str =
    "the user paused the run on this desktop; observe again once they resume it";
/// The states and role of an element an observation lists, as the image's helper names them.
pub const FOCUSED_STATE: &str = "focused";
pub const EDITABLE_STATE: &str = "editable";
pub const MULTI_LINE_STATE: &str = "multi_line";
pub const TERMINAL_ROLE: &str = "terminal";
/// Why the desktop sent none of a run's input: the active window belongs to none of its apps.
pub const OUTSIDE_RUN_APPS: &str = "the active window belongs to none of the run's apps";
/// The field of a `get` answer that says the user holds the desktop now.
pub const USER_HOLDS_FIELD: &str = "user_holds";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentCall {
    pub version: u32,
    /// The session whose agent makes the call, which a computer it creates records as its creator.
    /// Never on the wire: a caller over the server's socket names it in a header, which the server
    /// keeps only once the caller proves it holds the session.
    #[serde(skip)]
    pub session: Option<String>,
    /// The space the agent works in. A session the server has stored counts in the space it is
    /// stored under instead.
    #[serde(default)]
    pub space: CallerSpace,
    /// Made by the user at the command line, which a computer it creates records as its creator.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub user: bool,
    /// The ID of the computer the user approved the call in, which the server refuses the call
    /// for when another computer has since taken its name.
    #[serde(default)]
    pub computer: Option<String>,
    /// The boot seen at approval. Restarting a computer keeps its ID but replaces its guest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<ComputerReview>,
    /// The desktop's control generation when the call was checked, before any approval, which
    /// refuses its input once the user took the desktop since.
    #[serde(default)]
    pub control: Option<u64>,
    /// The call of a run that makes it, new for each call, which a desktop driven by a later
    /// call of the run, or by none, refuses the input and drive events of.
    #[serde(default)]
    pub lease: Option<u64>,
    /// The linked machine that runs the computer, by the hub's id for it; the machine of the
    /// server the call reaches when `None`. The hub clears it once it forwards the call there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    /// The apps the run that sends this input is scoped to, which the desktop checks the active
    /// window against while it holds the input, and sends nothing outside of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apps: Option<Vec<String>>,
    pub request: AgentRequest,
}

/// Whether the active window of app `app` is one a run scoped to `apps` may send input to.
pub fn in_apps(apps: Option<&[String]>, app: Option<&str>) -> bool {
    apps.is_none_or(|apps| {
        app.is_some_and(|app| apps.iter().any(|allowed| allowed.eq_ignore_ascii_case(app)))
    })
}

/// A linked computer can change its next version without rebooting, and a firewall can
/// change while it runs. The caller returns this snapshot with the approved ID and boot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComputerReview {
    pub template: Option<ComputerId>,
    pub version: Option<u32>,
    pub pinned: Option<u32>,
    pub next_version: Option<u32>,
    pub digest: Option<String>,
    pub home_gib: Option<u32>,
    pub deadline_ms: Option<u64>,
    pub firewall_revision: u64,
    pub network: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrivateKind {
    Linked,
    Disposable,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrivateNetwork {
    Offline,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrivateLaunch {
    pub kind: PrivateKind,
    pub name: String,
    pub image: String,
    pub version: Option<u32>,
    pub digest: Option<String>,
    pub cpus: u32,
    pub memory_mib: u32,
    pub disk_gib: u32,
    pub home_gib: u32,
    pub minutes: Option<u32>,
    pub network: PrivateNetwork,
}

impl PrivateLaunch {
    pub fn validate(&self) -> Result<(), &'static str> {
        if [self.cpus, self.memory_mib, self.disk_gib, self.home_gib].contains(&0) {
            return Err("Choose positive sizes for CPUs, memory, disk and /home.");
        }
        match (&self.kind, self.name.as_str(), self.minutes) {
            (PrivateKind::Linked, _, None) | (PrivateKind::Disposable, "auto", Some(1..)) => {}
            _ => {
                return Err(
                    "Only a disposable takes minutes. Give it the name `auto` and a positive lifetime in minutes.",
                );
            }
        }
        match (&self.kind, self.version, self.digest.as_deref()) {
            (_, Some(1..), None) if self.image.parse::<ComputerId>().is_ok() => Ok(()),
            (PrivateKind::Disposable, None, Some(digest))
                if digest.strip_prefix("sha256:").is_some_and(|hex| {
                    hex.len() == SHA256_HEX
                        && hex
                            .bytes()
                            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
                }) =>
            {
                Ok(())
            }
            _ => Err(
                "Choose a published template ID and version, or for a disposable, an image ID and its local_digest.",
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferMode {
    Move,
    Copy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TemplateMode {
    Mirror,
    Fork,
}

/// The fields shown at approval. Send the original plan back to the hub, including
/// its identity, revision and firewall checks.
#[derive(Deserialize)]
pub struct TransferReview {
    pub to: String,
    /// What people call each machine the plan names, by its ID.
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    pub mode: TransferMode,
    pub items: Vec<TransferItem>,
    pub mirrors: Vec<TransferMirror>,
    pub skipped: Vec<TransferSkip>,
    pub target: TransferSpace,
}

impl TransferReview {
    /// The label of machine `id`, or the ID when the hub sent none.
    pub fn label<'a>(&'a self, id: &'a str) -> &'a str {
        self.labels.get(id).map_or(id, String::as_str)
    }
}

#[derive(Deserialize)]
pub struct TransferItem {
    pub id: ComputerId,
    pub node: String,
    pub name: String,
    pub proposed_name: String,
    pub running: bool,
    pub template_mode: Option<TemplateMode>,
    #[serde(default)]
    pub route: Option<TransferRoute>,
    /// A running source starts again once its copy is made.
    #[serde(default)]
    pub restarts: bool,
    #[serde(default)]
    pub target_firewall: Option<TransferFirewall>,
}

/// How a copy gets its firewall on the target, and why it differs from the source's.
#[derive(Deserialize)]
pub struct TransferFirewall {
    pub reason: Option<String>,
    #[serde(default)]
    source: Option<FirewallSource>,
    #[serde(default)]
    destination: Value,
}

impl TransferFirewall {
    /// The name of the hub profile the copy follows on the target, through that machine's copy of
    /// it.
    pub fn follows_hub_profile(&self) -> Option<&str> {
        self.destination.get(HUB_PROFILE_BINDING)?;
        self.source.as_ref()?.name.as_deref()
    }
}

#[derive(Deserialize)]
struct FirewallSource {
    #[serde(default)]
    name: Option<String>,
}

/// How a transfer's bytes travel. A relayed one passes through the hub between two other
/// machines, so it crosses two links.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferRoute {
    Direct,
    Relayed,
}

#[derive(Deserialize)]
pub struct TransferMirror {
    pub template: ComputerId,
    pub home: String,
    pub name: String,
    pub versions: Vec<u32>,
    pub size_bytes: u64,
    pub explicit: bool,
}

#[derive(Deserialize)]
pub struct TransferSkip {
    pub name: String,
    pub node: String,
    pub reason: String,
}

#[derive(Deserialize)]
pub struct TransferSpace {
    /// About what the transfer sends: what the disks hold, not their capacity.
    #[serde(default)]
    pub send_bytes: u64,
    pub needed_bytes: u64,
    pub free_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum AgentRequest {
    Images,
    Published {},
    Private {
        launch: PrivateLaunch,
    },
    Templates {
        request: Value,
    },
    Launches {
        request: Value,
    },
    Firewall {
        request: Value,
    },
    List,
    Create {
        name: String,
        image: String,
        #[serde(default)]
        cpus: Option<u32>,
        #[serde(default)]
        memory_mib: Option<u32>,
        #[serde(default)]
        disk_gib: Option<u32>,
        #[serde(default)]
        network: Option<ComputerNetwork>,
        /// Turns off sudo and every other set-user-ID program. Servers that predate it refuse
        /// the whole request rather than create the computer unrestricted.
        #[serde(default, skip_serializing_if = "Not::not")]
        restrict_admin: bool,
    },
    Get {
        name: String,
    },
    Start {
        name: String,
    },
    Stop {
        name: String,
    },
    Remove {
        name: String,
        #[serde(default)]
        stop: bool,
    },
    Exec {
        name: String,
        command: String,
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
        #[serde(default)]
        timeout_sec: Option<u64>,
    },
    /// `length` bytes of the file from `offset`, as text.
    Read {
        name: String,
        path: String,
        #[serde(default)]
        offset: Option<u64>,
        #[serde(default)]
        length: Option<usize>,
    },
    Write {
        name: String,
        path: String,
        text: String,
    },
    /// `data` is the file's bytes in base64.
    Upload {
        name: String,
        path: String,
        data: String,
    },
    Download {
        name: String,
        path: String,
    },
    /// Opens a terminal in computer `name`, or names `terminal`, one already open there.
    Terminal {
        name: String,
        #[serde(default)]
        terminal: Option<u64>,
    },
    Send {
        terminal: u64,
        keys: String,
    },
    Screen {
        terminal: u64,
    },
    Since {
        terminal: u64,
        #[serde(default)]
        cursor: Option<u64>,
    },
    Resize {
        terminal: u64,
        cols: u16,
        rows: u16,
    },
    Close {
        terminal: u64,
    },
    /// The computer a terminal runs in, and the session that opened it.
    Describe {
        terminal: u64,
    },
    /// A PNG of computer `name`'s desktop whose longer edge is at most `max_dimension`. Without
    /// `fresh`, a note naming the session's newest screenshot when the screen looks the same.
    Screenshot {
        name: String,
        #[serde(default)]
        max_dimension: Option<u32>,
        #[serde(default)]
        fresh: bool,
        /// Asked again for the PNG of a look the agent was already shown the windows of, which
        /// reads no windows and leaves what the session saw last as it was.
        #[serde(default, skip_serializing_if = "Not::not")]
        reask: bool,
    },
    /// The pointer calls take (`x`, `y`) in the pixels of screenshot `screenshot_id`.
    Click {
        name: String,
        x: u32,
        y: u32,
        screenshot_id: String,
        #[serde(default)]
        button: PointerButton,
        /// Answers a screenshot of the screen once the input settled.
        #[serde(default)]
        screenshot: bool,
    },
    DoubleClick {
        name: String,
        x: u32,
        y: u32,
        screenshot_id: String,
        #[serde(default)]
        button: PointerButton,
        /// Answers a screenshot of the screen once the input settled.
        #[serde(default)]
        screenshot: bool,
    },
    Move {
        name: String,
        x: u32,
        y: u32,
        screenshot_id: String,
        /// Answers a screenshot of the screen once the input settled.
        #[serde(default)]
        screenshot: bool,
    },
    Drag {
        name: String,
        x: u32,
        y: u32,
        to_x: u32,
        to_y: u32,
        screenshot_id: String,
        #[serde(default)]
        button: PointerButton,
        /// Answers a screenshot of the screen once the input settled.
        #[serde(default)]
        screenshot: bool,
    },
    /// Turns the wheel `dx` notches right and `dy` down, negative for left and up.
    Scroll {
        name: String,
        x: u32,
        y: u32,
        screenshot_id: String,
        #[serde(default)]
        dx: i32,
        #[serde(default)]
        dy: i32,
        /// Answers a screenshot of the screen once the input settled.
        #[serde(default)]
        screenshot: bool,
    },
    Type {
        name: String,
        text: String,
        /// Answers a screenshot of the screen once the input settled.
        #[serde(default)]
        screenshot: bool,
    },
    /// Presses key combos like `ctrl+l`, separated by spaces.
    Key {
        name: String,
        keys: String,
        /// Answers a screenshot of the screen once the input settled.
        #[serde(default)]
        screenshot: bool,
    },
    /// Sets the desktop's clipboard to `text`, or answers it when `text` is unset.
    Clipboard {
        name: String,
        #[serde(default)]
        text: Option<String>,
    },
    /// The elements of computer `name`'s active window, with a screenshot whose pixels their
    /// centers count in. `marks` draws each element's number on a copy of it. A `run` that
    /// drives the desktop also reads what the user told it.
    Observe {
        name: String,
        #[serde(default)]
        max_dimension: Option<u32>,
        #[serde(default)]
        marks: bool,
        #[serde(default)]
        run: Option<String>,
    },
    /// Sends `op` to the center of element `element` of observation `observation`, once the
    /// element is found again as it was observed.
    Act {
        name: String,
        observation: String,
        element: String,
        op: ElementOp,
        /// For `type`, the text typed once the element is clicked; for `key`, the combos pressed.
        #[serde(default)]
        text: Option<String>,
        /// Answers a screenshot of the screen once the input settled.
        #[serde(default)]
        screenshot: bool,
    },
    /// Waits up to `timeout_sec` for exactly one element of role `role` named `label` in the
    /// active window.
    WaitFor {
        name: String,
        role: String,
        label: String,
        #[serde(default)]
        timeout_sec: Option<u64>,
    },
    /// Checks that computer `name` has a desktop to show, and answers its size.
    Desktop {
        name: String,
    },
    /// Tells computer `name`'s desktop viewers about the run that drives it.
    Drive {
        name: String,
        event: RunEvent,
    },
    /// Hands computer `name`'s desktop to the user, and answers the hold to wait on. With `hold`,
    /// waits on that hold again, or answers how it ended.
    Handoff {
        name: String,
        #[serde(default)]
        reason: Option<String>,
        #[serde(default)]
        hold: Option<u64>,
    },
    /// Waits a while for the user to hand back `hold`.
    AwaitHandBack {
        name: String,
        hold: u64,
    },
    /// What the approval card shows for desktop input `request`: the screen around its target
    /// with a marker, or the keys it presses.
    Preview {
        request: Box<AgentRequest>,
    },
    /// Waits a while for the user to take computer `name`'s desktop past control generation
    /// `control`.
    AwaitControl {
        name: String,
        control: u64,
    },
    /// Stops waiting for `hold`, leaving the user in control. Without `hold`, stops waiting for
    /// the session's own pending hold, whose answer never arrived.
    ForgetWait {
        name: String,
        #[serde(default)]
        hold: Option<u64>,
    },
    /// What updating computers `names` upgrades and skips, every computer for the user when
    /// `names` is empty.
    UpdatePlan {
        names: Vec<String>,
    },
    /// Upgrades the packages of computers `names` as [`AgentRequest::UpdatePlan`] plans it, and
    /// waits up to `wait_sec` for the job to end. A session's call carries the `plan` the user
    /// approved, which the server refuses the call for once it plans otherwise.
    Update {
        names: Vec<String>,
        #[serde(default)]
        restart_followers: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plan: Option<UpdatePlanReply>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait_sec: Option<u64>,
    },
    /// Waits up to `wait_sec` for update job `job` to end, and answers it as it stands.
    UpdateStatus {
        job: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait_sec: Option<u64>,
    },
    /// The user's request to the server's update jobs, as the web page sends it.
    Updates {
        request: Value,
    },
    TransferPlan {
        names: Vec<String>,
        to: String,
        mode: TransferMode,
        template_mode: Option<TemplateMode>,
    },
    Transfer {
        names: Vec<String>,
        to: String,
        mode: TransferMode,
        template_mode: Option<TemplateMode>,
        plan: Value,
        #[serde(default)]
        names_map: BTreeMap<ComputerId, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait_sec: Option<u64>,
    },
    TransferStatus {
        job: ComputerId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait_sec: Option<u64>,
    },
    TransferCancel {
        job: ComputerId,
    },
    TemplateMirrors {
        name: String,
        remove: Option<String>,
    },
}

/// What an update plan answers: the computers it upgrades and the ones it skips, with why.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdatePlanReply {
    pub targets: Vec<UpdateTargetReply>,
    pub skipped: Vec<UpdateSkipReply>,
}

impl UpdatePlanReply {
    /// Whether `other` upgrades and skips the same computers in the same way, whichever of them
    /// runs now.
    pub fn same_as(&self, other: &Self) -> bool {
        let shape = |plan: &Self| {
            plan.targets
                .iter()
                .map(|target| UpdateTargetReply {
                    running: false,
                    ..target.clone()
                })
                .collect::<Vec<_>>()
        };
        self.skipped == other.skipped && shape(self) == shape(other)
    }
}

/// A computer an update upgrades: an independent one, or a template's draft whose upgrade
/// becomes the template's next version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateTargetReply {
    pub id: ComputerId,
    pub name: String,
    pub template: bool,
    pub running: bool,
    /// The linked computers named that get the template's update.
    pub linked: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateSkipReply {
    pub name: String,
    pub reason: String,
}

/// Where a hold the agent waits on stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum HoldState {
    /// The call's time ran out with the user still holding the desktop.
    Waiting {
        hold: u64,
    },
    HandedBack {
        note: Option<String>,
    },
    /// The user kept the desktop and told the session to stop waiting.
    Stopped,
    /// The session stopped waiting when its call was cancelled.
    Forgotten,
    Closed,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PointerButton {
    #[default]
    Left,
    Middle,
    Right,
}

/// What an `act` does at an element's center.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ElementOp {
    Click,
    DoubleClick,
    RightClick,
    /// Clicks, then types the call's text.
    Type,
    /// Types the call's text into the element without a click, once it is found to hold the
    /// keyboard focus. Only a run sends it.
    TypeFocused,
    /// Presses the call's key combos without a click, once the element is found to hold the
    /// keyboard focus. Only a run sends it.
    Key,
}

impl AgentRequest {
    pub fn hub_only(&self) -> bool {
        matches!(
            self,
            Self::TransferPlan { .. }
                | Self::Transfer { .. }
                | Self::TransferStatus { .. }
                | Self::TransferCancel { .. }
                | Self::TemplateMirrors { .. }
        )
    }

    /// Whether the request only reads, so plan mode allows it.
    pub fn is_read_only(&self) -> bool {
        matches!(
            self,
            Self::Images
                | Self::Published {}
                | Self::List
                | Self::Get { .. }
                | Self::Read { .. }
                | Self::Screen { .. }
                | Self::Since { .. }
                | Self::Screenshot { .. }
                | Self::Observe { .. }
                | Self::WaitFor { .. }
                | Self::Clipboard { text: None, .. }
                | Self::UpdatePlan { .. }
                | Self::TransferPlan { .. }
                | Self::TransferStatus { .. }
                | Self::UpdateStatus { .. }
        )
    }

    /// Whether the request sends input to a desktop: a pointer, key or text event, an `act`, a
    /// clipboard write, or a new screen size.
    pub fn sends_input(&self) -> bool {
        matches!(
            self,
            Self::Click { .. }
                | Self::DoubleClick { .. }
                | Self::Move { .. }
                | Self::Drag { .. }
                | Self::Scroll { .. }
                | Self::Type { .. }
                | Self::Key { .. }
                | Self::Act { .. }
                | Self::Clipboard { text: Some(_), .. }
        )
    }

    /// The computer the request acts on, `None` for one about all of them or a terminal, which
    /// the server knows the computer of.
    pub fn computer(&self) -> Option<&str> {
        match self {
            Self::Create { name, .. }
            | Self::Get { name }
            | Self::Start { name }
            | Self::Stop { name }
            | Self::Remove { name, .. }
            | Self::Exec { name, .. }
            | Self::Read { name, .. }
            | Self::Write { name, .. }
            | Self::Upload { name, .. }
            | Self::Download { name, .. }
            | Self::Terminal { name, .. }
            | Self::Screenshot { name, .. }
            | Self::Click { name, .. }
            | Self::DoubleClick { name, .. }
            | Self::Move { name, .. }
            | Self::Drag { name, .. }
            | Self::Scroll { name, .. }
            | Self::Type { name, .. }
            | Self::Key { name, .. }
            | Self::Clipboard { name, .. }
            | Self::Observe { name, .. }
            | Self::Act { name, .. }
            | Self::WaitFor { name, .. }
            | Self::Desktop { name }
            | Self::Drive { name, .. }
            | Self::Handoff { name, .. }
            | Self::AwaitHandBack { name, .. }
            | Self::AwaitControl { name, .. }
            | Self::ForgetWait { name, .. } => Some(name),
            Self::Preview { request } => request.computer(),
            Self::Images
            | Self::Published {}
            | Self::Private { .. }
            | Self::Templates { .. }
            | Self::Launches { .. }
            | Self::Firewall { .. }
            | Self::List
            | Self::Send { .. }
            | Self::Screen { .. }
            | Self::Since { .. }
            | Self::Resize { .. }
            | Self::Close { .. }
            | Self::Describe { .. }
            | Self::UpdatePlan { .. }
            | Self::Update { .. }
            | Self::UpdateStatus { .. }
            | Self::TransferPlan { .. }
            | Self::Transfer { .. }
            | Self::TransferStatus { .. }
            | Self::TransferCancel { .. }
            | Self::TemplateMirrors { .. }
            | Self::Updates { .. } => None,
        }
    }

    /// The terminal the request acts on, as the server numbers it.
    pub fn terminal(&self) -> Option<u64> {
        match self {
            Self::Terminal { terminal, .. } => *terminal,
            Self::Send { terminal, .. }
            | Self::Screen { terminal }
            | Self::Since { terminal, .. }
            | Self::Resize { terminal, .. }
            | Self::Close { terminal }
            | Self::Describe { terminal } => Some(*terminal),
            Self::Images
            | Self::Published {}
            | Self::Private { .. }
            | Self::Templates { .. }
            | Self::Launches { .. }
            | Self::Firewall { .. }
            | Self::List
            | Self::Create { .. }
            | Self::Get { .. }
            | Self::Start { .. }
            | Self::Stop { .. }
            | Self::Remove { .. }
            | Self::Exec { .. }
            | Self::Read { .. }
            | Self::Write { .. }
            | Self::Upload { .. }
            | Self::Download { .. }
            | Self::Screenshot { .. }
            | Self::Click { .. }
            | Self::DoubleClick { .. }
            | Self::Move { .. }
            | Self::Drag { .. }
            | Self::Scroll { .. }
            | Self::Type { .. }
            | Self::Key { .. }
            | Self::Clipboard { .. }
            | Self::Observe { .. }
            | Self::Act { .. }
            | Self::WaitFor { .. }
            | Self::Desktop { .. }
            | Self::Drive { .. }
            | Self::Handoff { .. }
            | Self::AwaitHandBack { .. }
            | Self::AwaitControl { .. }
            | Self::Preview { .. }
            | Self::ForgetWait { .. }
            | Self::UpdatePlan { .. }
            | Self::Update { .. }
            | Self::UpdateStatus { .. }
            | Self::TransferPlan { .. }
            | Self::Transfer { .. }
            | Self::TransferStatus { .. }
            | Self::TransferCancel { .. }
            | Self::TemplateMirrors { .. }
            | Self::Updates { .. } => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentReply {
    Ok(Value),
    Error(String),
}

impl From<AgentReply> for Result<Value, String> {
    fn from(reply: AgentReply) -> Self {
        match reply {
            AgentReply::Ok(value) => Ok(value),
            AgentReply::Error(message) => Err(message),
        }
    }
}

/// What an `exec` answers: each stream rendered as the shell tool renders it, its newest bytes
/// kept, and how the command ended.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ExecReply {
    pub stdout: RenderedStream,
    pub stderr: RenderedStream,
    /// The UTF-8 bytes each stream decoded to, kept or not.
    pub stdout_utf8_bytes: u64,
    pub stderr_utf8_bytes: u64,
    /// The decoded chunks the command wrote.
    pub chunks: u64,
    /// `None` when the command was killed for its time or its output.
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub output_limit_exceeded: bool,
    pub duration_ms: u64,
}

/// What `read` answers: the text from `offset` up to `next`, where the next page starts.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ReadReply {
    pub text: String,
    pub offset: u64,
    pub next: u64,
    pub eof: bool,
}

/// What `describe` answers: the computer as `get` answers it, and the session that opened the
/// terminal, `None` when a person or a call outside a session did.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DescribeReply {
    pub computer: Value,
    #[serde(default)]
    pub opener: Option<String>,
}

/// What `since` answers: terminal output from `from` up to `cursor`, as text with escape
/// sequences stripped and progress frames collapsed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SinceReply {
    pub text: String,
    /// Where the next `since` goes on from.
    pub cursor: u64,
    /// Where `text` starts, later than the cursor asked for when the terminal dropped older
    /// output or more came than one answer holds.
    pub from: u64,
    pub exited: bool,
}

/// What `screenshot` answers: the PNG in base64, its size, and the ID the pointer calls name it by.
/// No PNG when the screen looked as it did in screenshot `unchanged_since`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScreenshotReply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub png: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unchanged_since: Option<String>,
    pub width: u32,
    pub height: u32,
    pub screenshot_id: String,
    /// The desktop's windows when it was taken, which their applications name themselves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop: Option<DesktopReply>,
    /// Why the windows are missing, when the image lists them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows_error: Option<String>,
}

/// The windows beside a screenshot: what changed since the session's last look, the current
/// workspace, the pointer, and the windows, the topmost first, in the screenshot's pixels.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopReply {
    #[serde(flatten)]
    pub tracked: Option<TrackedReply>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<WorkspaceReply>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pointer: Option<[u32; 2]>,
    pub windows: Vec<WindowReply>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows_total: Option<usize>,
    #[serde(default, skip_serializing_if = "Not::not")]
    pub windows_truncated: bool,
}

/// What changed since screenshot `since`, the session's last look, `None` for its first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackedReply {
    pub since: Option<String>,
    pub changes: Vec<ChangeReply>,
    #[serde(default, skip_serializing_if = "Not::not")]
    pub changes_truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceReply {
    pub index: u32,
    pub count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowReply {
    pub id: String,
    /// `notification` or `menu`, none for a window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Not::not")]
    pub active: bool,
    #[serde(default, skip_serializing_if = "Not::not")]
    pub minimized: bool,
    #[serde(default, skip_serializing_if = "Not::not")]
    pub maximized: bool,
    #[serde(default, skip_serializing_if = "Not::not")]
    pub fullscreen: bool,
    #[serde(default, skip_serializing_if = "Not::not")]
    pub modal: bool,
    #[serde(default, skip_serializing_if = "Not::not")]
    pub attention: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dialog_of: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<[u32; 4]>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeReply {
    pub change: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<u32>,
    #[serde(default, skip_serializing_if = "Not::not")]
    pub closed: bool,
}

/// What pointer and key calls answer: the events sent, whether the screen changed once it
/// settled, anywhere and around a pointer call's target, and the screenshot the call asked for.
/// `settled` is false when the desktop did not draw its screen again after the input, which
/// leaves what changed unknown, `note` tells why `changed` is unknown on a settled screen, and
/// `screenshot_error` tells why a screenshot asked for is missing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InputReply {
    pub sent: usize,
    #[serde(default)]
    pub changed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_near: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default = "settled_default", skip_serializing_if = "is_settled")]
    pub settled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot: Option<ScreenshotReply>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot_error: Option<String>,
}

fn settled_default() -> bool {
    true
}

fn is_settled(settled: &bool) -> bool {
    *settled
}

/// What `preview` answers: the screen around the target with a marker, as a PNG in base64, and
/// the keys the input presses, spelled out.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PreviewReply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub png: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keys: Option<String>,
}

/// What `await_control` answers: why the agent's call is refused once the user took the desktop
/// or it stopped, `None` while neither happened.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ControlReply {
    #[serde(default)]
    pub took_control: Option<String>,
}

/// What reading the clipboard answers: its text, cut at [`MAX_CLIPBOARD_BYTES`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClipboardReply {
    pub text: String,
    pub truncated: bool,
}

/// What `observe` answers: the observation's id, which `act` names, the active window's title
/// and the name its application gives itself, its elements, the foreground first, and the screenshot their centers count in.
/// `screenshot_only` is true when the window shows no element, as for an application without
/// an accessibility tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObserveReply {
    pub observation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    pub elements: Vec<ElementReply>,
    pub truncated: bool,
    pub screenshot_only: bool,
    /// Why only the screenshot shows the desktop, when the elements could not be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub screenshot: ScreenshotReply,
    /// The screenshot with each element's number drawn on it, when the call asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marks: Option<MarksReply>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marks_error: Option<String>,
    /// What the user told the run that drives the desktop, when the call named it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<RunControl>,
    /// The computer's image does not list its windows.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub windows_unavailable: bool,
}

/// An element as the agent is shown it, its center in the pixels of the observation's
/// screenshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElementReply {
    pub id: String,
    pub role: String,
    pub label: String,
    pub center: [u32; 2],
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub states: Vec<String>,
    /// Whether it belongs to a panel or the desktop rather than the active window.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub shell: bool,
    /// A terminal's text, its newest characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// For an element that takes text, the server's identity of it, the same across
    /// observations while the element lives. Absent when the element could not be told apart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
}

/// An image in base64, a PNG or a JPEG as `mime` says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarksReply {
    pub mime: String,
    pub data: String,
}

/// How an `act` ended. Only `stale_before_input` sent nothing, so only it is safe to retry after
/// a new observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActResult {
    StaleBeforeInput,
    SentEffectUnknown,
    Changed,
    Unchanged,
}

/// What `act` answers: how it ended, why when the input was not sent, its effect is unknown, or
/// only a caret-sized area changed, and the input's report once it was sent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActReply {
    pub result: ActResult,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<InputReply>,
}

/// What `wait_for` answers: the element found, or why none was, and how long it waited.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitForReply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub found: Option<FoundReply>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub waited_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundReply {
    pub role: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
}

#[cfg(test)]
mod tests {
    use caudra_storage::id::ComputerId;
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{AgentRequest, UpdatePlanReply, UpdateSkipReply, UpdateTargetReply};

    const DRAFT: &str = "base";
    const LINKED: &str = "box";
    const OFFLINE: &str = "lab";
    const NO_NETWORK: &str = "it has no network";
    const JOB: u64 = 3;
    const WAIT_SEC: u64 = 90;

    fn plan(id: ComputerId, running: bool) -> UpdatePlanReply {
        UpdatePlanReply {
            targets: vec![UpdateTargetReply {
                id,
                name: DRAFT.to_owned(),
                template: true,
                running,
                linked: vec![LINKED.to_owned()],
            }],
            skipped: vec![UpdateSkipReply {
                name: OFFLINE.to_owned(),
                reason: NO_NETWORK.to_owned(),
            }],
        }
    }

    #[test_case(json!({"action": "update_plan", "names": [LINKED]}) ; "a_plan")]
    #[test_case(json!({"action": "update", "names": [LINKED], "restart_followers": true, "wait_sec": WAIT_SEC}) ; "an_update")]
    #[test_case(json!({"action": "update_status", "job": JOB}) ; "a_status")]
    #[test_case(json!({"action": "updates", "request": {"protocol": 1, "action": "list"}}) ; "the_users_passthrough")]
    #[test_case(json!({"action":"transfer_plan","names":[LINKED],"to":"self","mode":"copy","template_mode":"mirror"}) ; "transfer_plan")]
    #[test_case(json!({"action":"transfer","names":[LINKED],"to":"self","mode":"copy","template_mode":"fork","plan":{"items":[]},"names_map":{},"wait_sec":WAIT_SEC}) ; "transfer")]
    #[test_case(json!({"action":"transfer_status","job":ComputerId::generate()}) ; "transfer_status")]
    fn a_job_request_reads_back_as_written(written: Value) {
        let request: AgentRequest = serde_json::from_value(written.clone()).unwrap();

        assert_eq!(serde_json::to_value(&request).unwrap(), written);
        assert_eq!((request.computer(), request.terminal()), (None, None));
    }

    #[test]
    fn an_update_carries_its_approved_plan() {
        let approved = plan(ComputerId::generate(), false);
        let request = AgentRequest::Update {
            names: vec![LINKED.to_owned()],
            restart_followers: false,
            plan: Some(approved.clone()),
            wait_sec: None,
        };

        let read: AgentRequest =
            serde_json::from_value(serde_json::to_value(&request).unwrap()).unwrap();

        assert_eq!(read, request);
    }

    #[test]
    fn a_plan_stays_the_same_whichever_computer_started_since() {
        let id = ComputerId::generate();

        assert!(plan(id, false).same_as(&plan(id, true)));
    }

    #[test_case(|plan| plan.targets[0].linked.clear() ; "a_linked_computer_less")]
    #[test_case(|plan| plan.targets[0].template = false ; "no_longer_a_template")]
    #[test_case(|plan| plan.targets[0].id = ComputerId::generate() ; "another_computer_under_its_name")]
    #[test_case(|plan| plan.skipped.clear() ; "a_skip_less")]
    fn a_plan_that_changes_what_it_updates_differs(change: fn(&mut UpdatePlanReply)) {
        let approved = plan(ComputerId::generate(), false);
        let mut planned = approved.clone();
        change(&mut planned);

        assert!(!approved.same_as(&planned));
    }
}
