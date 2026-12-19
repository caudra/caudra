//! The desktop's windows, as the image's helper lists them with `--windows`: its output parsed
//! within strict bounds, each window on its own so one that does not hold never costs the rest,
//! and the list an agent is shown beside a screenshot, capped, in the screenshot's pixels.

use std::collections::{HashMap, HashSet};
use std::ops::Not;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use super::a11y::{
    self, Bounds, HELPER_VERSION, MAX_APP_CHARS, MAX_TITLE_CHARS, area, to_shot, valid_bounds,
};
use super::screen::Geometry;

/// The helper's argument that lists the windows.
pub const WINDOWS_FLAG: &str = "--windows";
/// The most output the window list may take, past which the helper is killed. The helper keeps
/// within it.
pub const MAX_WINDOWS_BYTES: usize = 64 * 1024;
/// How long listing the windows may run, past the helper's own limit of 2 seconds.
pub const WINDOWS_TIMEOUT: Duration = Duration::from_secs(3);
/// The most windows an answer lists.
pub const MAX_WINDOWS: usize = 20;
/// The most bytes the window context of one answer takes, as JSON.
pub const MAX_DESKTOP_BYTES: usize = 6 * 1024;
/// The most windows the helper lists.
const MAX_CLIENTS: usize = 64;
const MAX_SESSION_CHARS: usize = 64;
/// How short the budget cuts a title before it drops whole windows.
const SHORT_TITLE_CHARS: usize = 40;
const CUT_MARK: char = '…';
/// The name a window manager gives workspace N when the user named none.
const DEFAULT_WORKSPACE: &str = "Workspace";
/// What `_NET_WM_DESKTOP` holds for a window shown on every workspace.
const STICKY: u32 = u32::MAX;
const WINDOW_PREFIX: &str = "w";
const NOTIFICATION_PREFIX: &str = "n";
const MENU_PREFIX: &str = "m";
const NOTIFICATION_TYPE: &str = "notification";
const MENU_TYPES: [&str; 3] = ["popup_menu", "dropdown_menu", "combo"];
const UNLISTED_TYPES: [&str; 3] = ["desktop", "dock", "tooltip"];
const HIDDEN: &str = "hidden";
const MAXIMIZED_VERT: &str = "maximized_vert";
const MAXIMIZED_HORZ: &str = "maximized_horz";
const FULLSCREEN: &str = "fullscreen";
const MODAL: &str = "modal";
const DEMANDS_ATTENTION: &str = "demands_attention";
const TOO_LONG: &str = "it is longer than Caudra reads";
/// How much a window matters to an answer, [`rank`] says, the least first.
const ACTIVE_RANK: u8 = 0;
const ASKING_RANK: u8 = 1;
const POPUP_RANK: u8 = 2;
const CURRENT_RANK: u8 = 3;
const OTHER_RANK: u8 = 4;
const NO_SCREEN: &str = "it names no screen size";

#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum WindowsError {
    #[error("the window list could not be read: {0}")]
    Malformed(String),
    #[error("the window list has version {0}, not {HELPER_VERSION}")]
    Version(u32),
    #[error(
        "the window list was read on a {listed:?} screen, not the screenshot's {shown:?}, so it was left out"
    )]
    Size {
        listed: (u16, u16),
        shown: (u16, u16),
    },
    #[error("listing the windows failed: {0}")]
    Helper(String),
    #[error("the windows were not listed in time")]
    TimedOut,
}

/// What kind of window the agent is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Window,
    Notification,
    Menu,
}

impl Kind {
    fn prefix(self) -> &'static str {
        match self {
            Self::Window => WINDOW_PREFIX,
            Self::Notification => NOTIFICATION_PREFIX,
            Self::Menu => MENU_PREFIX,
        }
    }
}

/// One window as the helper listed it, its strings cleaned and its place checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Client {
    pub xid: u64,
    pub pid: Option<u32>,
    pub title: String,
    /// The class the application gives its window, which it chooses itself.
    pub class: String,
    pub kind: Kind,
    pub minimized: bool,
    pub maximized: bool,
    pub fullscreen: bool,
    pub modal: bool,
    pub attention: bool,
    /// The window it is a dialog of, when that one is listed too.
    pub transient_for: Option<u64>,
    /// Its workspace, `None` for one shown on every workspace.
    pub workspace: Option<u32>,
    /// Where it shows, in desktop pixels, while it shows on the current workspace.
    pub bounds: Option<Bounds>,
}

/// The desktop's windows, the topmost first, as one run of the helper read them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sample {
    /// The X server's token of its life, which changes once the desktop restarts.
    pub session: Option<String>,
    pub size: (u16, u16),
    pub pointer: Option<(i64, i64)>,
    pub workspace: Option<u32>,
    pub workspaces: Option<u32>,
    /// The current workspace's name.
    pub workspace_name: Option<String>,
    pub active: Option<u64>,
    pub clients: Vec<Client>,
    /// Whether the helper or validation left windows out.
    pub truncated: bool,
    /// Whether the windows moved or changed while the helper read them.
    pub moving: bool,
}

/// A sample and when its read began, which orders it against others.
#[derive(Debug, Clone)]
pub struct Read {
    pub sample: Sample,
    pub at: Instant,
}

#[derive(Deserialize)]
struct Versioned {
    version: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawOutput {
    #[serde(rename = "version")]
    _version: u32,
    screen: RawScreen,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawScreen {
    session: Option<String>,
    size: [u32; 2],
    pointer: Option<[i64; 2]>,
    desktop: Option<u32>,
    desktops: Option<u32>,
    names: Vec<String>,
    active: Option<u64>,
    clients: Vec<Value>,
    truncated: bool,
    moving: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawClient {
    xid: u64,
    pid: Option<u32>,
    title: String,
    class: String,
    #[serde(rename = "type")]
    kind: Option<String>,
    states: Vec<String>,
    urgent: bool,
    transient_for: Option<u64>,
    desktop: Option<u32>,
    bounds: Option<[i64; 4]>,
    managed: bool,
}

/// The helper's window list `output`, refused unless it is the version Caudra reads and within
/// bounds, with a reason that names no part of it. A window that does not hold is left out on its
/// own, as is every window whose id another one claims too, and a dialog's tie to a window not
/// listed is dropped.
pub fn parse(output: &[u8]) -> Result<Sample, WindowsError> {
    if output.len() > MAX_WINDOWS_BYTES {
        return Err(WindowsError::Malformed(TOO_LONG.to_owned()));
    }
    let Versioned { version } = serde_json::from_slice(output).map_err(malformed)?;
    if version != HELPER_VERSION {
        return Err(WindowsError::Version(version));
    }
    let RawOutput { screen, .. } = serde_json::from_slice(output).map_err(malformed)?;
    let [width, height] = screen.size;
    let size = match (u16::try_from(width), u16::try_from(height)) {
        (Ok(width), Ok(height)) if width > 0 && height > 0 => (width, height),
        _ => return Err(WindowsError::Malformed(NO_SCREEN.to_owned())),
    };
    let current = screen.desktop;
    let received = screen.clients.len();
    let mut clients: Vec<Client> = screen
        .clients
        .into_iter()
        .take(MAX_CLIENTS)
        .filter_map(|value| serde_json::from_value(value).ok())
        .filter_map(|raw| client(raw, current))
        .collect();
    let mut claims: HashMap<u64, usize> = HashMap::new();
    for client in &clients {
        *claims.entry(client.xid).or_default() += 1;
    }
    clients.retain(|client| claims[&client.xid] == 1);
    let listed: HashSet<u64> = clients.iter().map(|client| client.xid).collect();
    for client in &mut clients {
        client.transient_for = client
            .transient_for
            .filter(|parent| *parent != client.xid && listed.contains(parent));
    }
    Ok(Sample {
        session: screen.session.filter(|session| valid_session(session)),
        size,
        pointer: screen.pointer.map(|[x, y]| (x, y)),
        workspace: current,
        workspaces: screen.desktops,
        workspace_name: current
            .and_then(|index| screen.names.get(usize::try_from(index).ok()?))
            .map(|name| a11y::line(name, MAX_APP_CHARS)),
        active: screen.active.filter(|active| listed.contains(active)),
        truncated: screen.truncated || clients.len() < received,
        clients,
        moving: screen.moving,
    })
}

fn malformed(error: serde_json::Error) -> WindowsError {
    WindowsError::Malformed(a11y::unreadable(&error).to_owned())
}

fn valid_session(session: &str) -> bool {
    !session.is_empty()
        && session.chars().count() <= MAX_SESSION_CHARS
        && session
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn client(raw: RawClient, current: Option<u32>) -> Option<Client> {
    let kind = match raw.kind.as_deref() {
        Some(kind) if UNLISTED_TYPES.contains(&kind) => return None,
        Some(NOTIFICATION_TYPE) => Kind::Notification,
        Some(kind) if MENU_TYPES.contains(&kind) => Kind::Menu,
        _ if !raw.managed => return None,
        _ => Kind::Window,
    };
    let has = |state: &str| raw.states.iter().any(|raw| raw == state);
    let minimized = has(HIDDEN);
    let workspace = raw.desktop.filter(|desktop| *desktop != STICKY);
    let shown = !minimized && (workspace.is_none() || workspace == current);
    let bounds = raw
        .bounds
        .map(|[x, y, width, height]| Bounds {
            x,
            y,
            width,
            height,
        })
        .filter(|bounds| shown && valid_bounds(bounds));
    Some(Client {
        xid: raw.xid,
        pid: raw.pid,
        title: a11y::line(&raw.title, MAX_TITLE_CHARS),
        class: a11y::line(&raw.class, MAX_APP_CHARS),
        kind,
        minimized,
        maximized: has(MAXIMIZED_VERT) && has(MAXIMIZED_HORZ),
        fullscreen: has(FULLSCREEN),
        modal: has(MODAL),
        attention: raw.urgent || has(DEMANDS_ATTENTION),
        transient_for: raw.transient_for,
        workspace,
        bounds,
    })
}

/// The id the agent knows a window by in a look of `kind`, numbered `number`.
pub(super) fn window_id(kind: Kind, number: u64) -> String {
    format!("{}{number}", kind.prefix())
}

/// The windows' context as one answer shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DesktopContext {
    #[serde(flatten)]
    pub tracked: Option<Tracked>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<Workspace>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pointer: Option<[u32; 2]>,
    pub windows: Vec<Listed>,
    /// How many windows there were, when the list was cut.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub windows_total: Option<usize>,
    #[serde(skip_serializing_if = "Not::not")]
    pub windows_truncated: bool,
}

/// What changed since the look `since`, the screenshot of the caller's last look, `None` for its
/// first look at this desktop since it started.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Tracked {
    pub since: Option<String>,
    pub changes: Vec<Change>,
    #[serde(skip_serializing_if = "Not::not")]
    pub changes_truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Workspace {
    pub index: u32,
    pub count: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// A window as the agent is shown it, its bounds in the screenshot's pixels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Listed {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<Kind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(skip_serializing_if = "Not::not")]
    pub active: bool,
    #[serde(skip_serializing_if = "Not::not")]
    pub minimized: bool,
    #[serde(skip_serializing_if = "Not::not")]
    pub maximized: bool,
    #[serde(skip_serializing_if = "Not::not")]
    pub fullscreen: bool,
    #[serde(skip_serializing_if = "Not::not")]
    pub modal: bool,
    #[serde(skip_serializing_if = "Not::not")]
    pub attention: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dialog_of: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<u32>,
    /// Left, top, width and height.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bounds: Option<[u32; 4]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Opened,
    Closed,
    Focused,
    Retitled,
    Minimized,
    Restored,
    Maximized,
    Unmaximized,
    Fullscreen,
    Workspace,
    Notification,
    Menu,
    Moved,
}

/// One thing that changed among the windows, naming the window by its id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Change {
    pub change: ChangeKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    /// The window that was active before, for `focused`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_title: Option<String>,
    /// The workspace switched to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<u32>,
    /// For `menu`, that it closed.
    #[serde(skip_serializing_if = "Not::not")]
    pub closed: bool,
    #[serde(skip)]
    pub pid: Option<u32>,
}

impl Change {
    pub(super) fn of(change: ChangeKind, window: Option<String>) -> Self {
        Self {
            change,
            window,
            title: None,
            app: None,
            from: None,
            from_title: None,
            workspace: None,
            closed: false,
            pid: None,
        }
    }
}

/// How an answer shows the windows: on a screen of `geometry` in a screenshot `shot` pixels wide
/// and tall, only those that ask for attention when `compact`, and the titles of only the
/// windows of the processes `titled` names, when it names any.
pub struct View<'a> {
    pub geometry: &'a Geometry,
    pub shot: (u32, u32),
    pub compact: bool,
    pub titled: Option<&'a [u32]>,
}

/// The windows of `sample`, known by `ids`, as one answer shows them with what `tracked` found
/// changed: the [`MAX_WINDOWS`] that matter most, the topmost first, within
/// [`MAX_DESKTOP_BYTES`].
pub fn project(
    sample: &Sample,
    ids: &[String],
    tracked: Option<Tracked>,
    view: View<'_>,
) -> DesktopContext {
    let id_of: HashMap<u64, &String> = sample
        .clients
        .iter()
        .zip(ids)
        .map(|(client, id)| (client.xid, id))
        .collect();
    let titled = |pid: Option<u32>| {
        view.titled
            .is_none_or(|titled| pid.is_some_and(|pid| titled.contains(&pid)))
    };
    let full = !view.compact
        || tracked
            .as_ref()
            .is_none_or(|tracked| tracked.since.is_none() || !tracked.changes.is_empty());
    let active = sample.active;
    let parent = active.and_then(|xid| {
        sample
            .clients
            .iter()
            .find(|client| client.xid == xid)?
            .transient_for
    });
    let mut ranked: Vec<(u8, usize, Listed)> = sample
        .clients
        .iter()
        .zip(ids)
        .enumerate()
        .filter_map(|(index, (client, id))| {
            let rank = rank(client, sample.workspace, active, parent);
            (full || rank < CURRENT_RANK).then(|| {
                let listed = listed(client, id, &id_of, sample, &view, titled(client.pid));
                (rank, index, listed)
            })
        })
        .collect();
    let total = ranked.len();
    ranked.sort_by_key(|(rank, index, _)| (*rank, *index));
    ranked.truncate(MAX_WINDOWS);
    ranked.sort_by_key(|(_, index, _)| *index);
    let tracked = tracked.map(|mut tracked| {
        for change in &mut tracked.changes {
            if !titled(change.pid) {
                change.title = None;
                change.from_title = None;
            }
        }
        tracked
    });
    let (geometry, shot) = (view.geometry, view.shot);
    let pointer = sample.pointer.and_then(|(x, y)| {
        let (x, y) = (u16::try_from(x).ok()?, u16::try_from(y).ok()?);
        (x < geometry.width && y < geometry.height).then(|| {
            [
                to_shot(x, geometry.width, shot.0),
                to_shot(y, geometry.height, shot.1),
            ]
        })
    });
    let workspace = match (sample.workspace, sample.workspaces) {
        (Some(index), Some(count)) if count > 1 => Some(Workspace {
            index,
            count,
            name: sample
                .workspace_name
                .clone()
                .filter(|name| *name != format!("{DEFAULT_WORKSPACE} {}", index + 1)),
        }),
        _ => None,
    };
    let cut = ranked.len() < total;
    let mut desktop = DesktopContext {
        tracked,
        workspace,
        pointer,
        windows: Vec::new(),
        windows_total: cut.then_some(total),
        windows_truncated: sample.truncated || cut,
    };
    let mut ranks = Vec::with_capacity(ranked.len());
    for (rank, index, listed) in ranked {
        ranks.push((rank, index));
        desktop.windows.push(listed);
    }
    fit(&mut desktop, &mut ranks, total);
    desktop
}

/// How much a window matters, the least first: the active window and the window it is a dialog
/// of, modal windows and those asking for attention, notifications and menus, the rest of the
/// current workspace, then the other workspaces.
fn rank(client: &Client, current: Option<u32>, active: Option<u64>, parent: Option<u64>) -> u8 {
    if Some(client.xid) == active || Some(client.xid) == parent {
        ACTIVE_RANK
    } else if client.modal || client.attention {
        ASKING_RANK
    } else if client.kind != Kind::Window {
        POPUP_RANK
    } else if client.workspace.is_none() || client.workspace == current {
        CURRENT_RANK
    } else {
        OTHER_RANK
    }
}

fn listed(
    client: &Client,
    id: &str,
    id_of: &HashMap<u64, &String>,
    sample: &Sample,
    view: &View<'_>,
    titled: bool,
) -> Listed {
    let window = client.kind == Kind::Window;
    let bounds = client
        .bounds
        .as_ref()
        .map(|bounds| area(bounds, view.geometry, view.shot))
        .filter(|[_, _, width, height]| *width > 0 && *height > 0);
    Listed {
        id: id.to_owned(),
        kind: (!window).then_some(client.kind),
        title: Some(client.title.clone()).filter(|title| window && titled && !title.is_empty()),
        app: Some(client.class.clone()).filter(|class| !class.is_empty()),
        active: sample.active == Some(client.xid),
        minimized: client.minimized,
        maximized: client.maximized,
        fullscreen: client.fullscreen,
        modal: client.modal,
        attention: client.attention,
        dialog_of: client
            .transient_for
            .and_then(|parent| id_of.get(&parent))
            .map(|id| (*id).clone()),
        workspace: client
            .workspace
            .filter(|_| client.workspace != sample.workspace),
        bounds,
    }
}

/// Cuts `desktop` to [`MAX_DESKTOP_BYTES`]: the titles of the windows that matter least first,
/// then those of the changes, then whole windows, then changes.
fn fit(desktop: &mut DesktopContext, ranks: &mut Vec<(u8, usize)>, total: usize) {
    while bytes(desktop) > MAX_DESKTOP_BYTES {
        let least = |desktop: &DesktopContext, long: bool| {
            (0..ranks.len())
                .filter(|at| !long || desktop.windows[*at].title.as_deref().is_some_and(is_long))
                .max_by_key(|at| ranks[*at])
        };
        if let Some(at) = least(desktop, true) {
            shorten(&mut desktop.windows[at].title);
            continue;
        }
        let changes = desktop.tracked.as_mut().map(|tracked| &mut tracked.changes);
        if let Some(change) = changes.and_then(|changes| {
            changes.iter_mut().rev().find(|change| {
                change.title.as_deref().is_some_and(is_long)
                    || change.from_title.as_deref().is_some_and(is_long)
            })
        }) {
            shorten(&mut change.title);
            shorten(&mut change.from_title);
            continue;
        }
        if let Some(at) = least(desktop, false) {
            desktop.windows.remove(at);
            ranks.remove(at);
            desktop.windows_total = Some(total);
            desktop.windows_truncated = true;
            continue;
        }
        match desktop.tracked.as_mut() {
            Some(tracked) if !tracked.changes.is_empty() => {
                tracked.changes.pop();
                tracked.changes_truncated = true;
            }
            _ => break,
        }
    }
}

fn bytes(desktop: &DesktopContext) -> usize {
    serde_json::to_vec(desktop).map_or(usize::MAX, |json| json.len())
}

fn is_long(title: &str) -> bool {
    title.chars().count() > SHORT_TITLE_CHARS
}

fn shorten(title: &mut Option<String>) {
    if let Some(title) = title.as_mut().filter(|title| is_long(title)) {
        *title = title
            .chars()
            .take(SHORT_TITLE_CHARS - 1)
            .chain([CUT_MARK])
            .collect();
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{
        CUT_MARK, Change, ChangeKind, DesktopContext, HELPER_VERSION, Kind, MAX_DESKTOP_BYTES,
        MAX_TITLE_CHARS, MAX_WINDOWS, MAX_WINDOWS_BYTES, Sample, Tracked, View, WindowsError,
        parse, project,
    };
    use crate::desktop::a11y::TREE_VERSION;
    use crate::desktop::screen::Geometry;

    const WIDTH: u16 = 1280;
    const HEIGHT: u16 = 800;
    const SESSION: &str = "0123456789abcdef";
    const PID: u32 = 155;
    const OTHER_PID: u32 = 156;
    const TITLE: &str = "notes.txt - Mousepad";
    const CLASS: &str = "mousepad";
    const SINCE: &str = "s_1";
    const WIDE_CHAR: char = 'é';

    fn geometry() -> Geometry {
        Geometry {
            width: WIDTH,
            height: HEIGHT,
            generation: 0,
            epoch: 0,
        }
    }

    fn client(xid: u64, extra: Value) -> Value {
        let mut client = json!({
            "xid": xid, "pid": PID, "title": TITLE, "class": CLASS, "type": "normal",
            "states": [], "urgent": false, "transient_for": null, "desktop": 0,
            "bounds": [100, 100, 400, 300], "managed": true,
        });
        if let (Some(client), Value::Object(extra)) = (client.as_object_mut(), extra) {
            client.extend(extra);
        }
        client
    }

    fn output(clients: Vec<Value>, extra: Value) -> Vec<u8> {
        let mut screen = json!({
            "session": SESSION, "size": [WIDTH, HEIGHT], "pointer": [640, 400], "desktop": 0,
            "desktops": 4, "names": ["Workspace 1", "Workspace 2"], "active": null,
            "clients": clients, "truncated": false, "moving": false,
        });
        if let (Some(screen), Value::Object(extra)) = (screen.as_object_mut(), extra) {
            screen.extend(extra);
        }
        serde_json::to_vec(&json!({ "version": HELPER_VERSION, "screen": screen }))
            .expect("serializes")
    }

    fn sample(clients: Vec<Value>, extra: Value) -> Sample {
        parse(&output(clients, extra)).expect("parses")
    }

    fn ids(sample: &Sample) -> Vec<String> {
        (1..=sample.clients.len())
            .map(|n| format!("w{n}"))
            .collect()
    }

    fn shown(
        sample: &Sample,
        shot: (u32, u32),
        compact: bool,
        tracked: Option<Tracked>,
    ) -> DesktopContext {
        let geometry = geometry();
        let view = View {
            geometry: &geometry,
            shot,
            compact,
            titled: None,
        };
        project(sample, &ids(sample), tracked, view)
    }

    fn full(sample: &Sample) -> DesktopContext {
        shown(sample, (u32::from(WIDTH), u32::from(HEIGHT)), false, None)
    }

    fn xids(sample: &Sample) -> Vec<u64> {
        sample.clients.iter().map(|client| client.xid).collect()
    }

    #[test_case(json!({ "xid": "one" }) ; "a_mistyped_field")]
    #[test_case(json!({ "colour": "red" }) ; "an_unknown_field")]
    #[test_case(json!({ "managed": false }) ; "an_unmanaged_window")]
    #[test_case(json!({ "type": "dock" }) ; "a_panel")]
    #[test_case(json!({ "type": "tooltip", "managed": false }) ; "a_tooltip")]
    fn a_window_that_does_not_hold_is_dropped_and_the_rest_kept(bad: Value) {
        let sample = sample(
            vec![client(1, json!({})), client(2, bad), client(3, json!({}))],
            json!({}),
        );
        assert_eq!(xids(&sample), [1, 3]);
        assert!(sample.truncated);
    }

    #[test]
    fn windows_that_claim_one_id_are_all_dropped() {
        let sample = sample(
            vec![
                client(1, json!({})),
                client(2, json!({})),
                client(1, json!({})),
            ],
            json!({}),
        );
        assert_eq!(xids(&sample), [2]);
        assert!(sample.truncated);
    }

    #[test]
    fn helper_truncation_survives_projection_below_the_display_cap() {
        let sample = sample(vec![client(1, json!({}))], json!({ "truncated": true }));
        let desktop = full(&sample);
        assert!(desktop.windows_truncated);
        assert_eq!(desktop.windows_total, None);
    }

    #[test_case(9 ; "a_window_not_listed")]
    #[test_case(2 ; "itself")]
    fn a_dialog_of_loses_its_parent(parent: u64) {
        let sample = sample(
            vec![
                client(1, json!({})),
                client(2, json!({ "transient_for": parent })),
            ],
            json!({ "active": 9 }),
        );
        assert_eq!(sample.clients[1].transient_for, None);
        assert_eq!(sample.active, None);
    }

    #[test]
    fn the_tree_is_refused_as_another_version() {
        let output = serde_json::to_vec(&json!({ "version": TREE_VERSION, "tree": null }))
            .expect("serializes");
        assert_eq!(parse(&output), Err(WindowsError::Version(TREE_VERSION)));
    }

    #[test_case(vec![b' '; MAX_WINDOWS_BYTES + 1] ; "past_the_limit")]
    #[test_case(output(vec![], json!({ "size": [0, HEIGHT] })) ; "without_a_screen_size")]
    #[test_case(output(vec![], json!({ "colour": "red" })) ; "with_an_unknown_field")]
    fn output_that_does_not_hold_is_refused(output: Vec<u8>) {
        assert!(matches!(parse(&output), Err(WindowsError::Malformed(_))));
    }

    #[test_case(&["maximized_vert", "maximized_horz"], true ; "both_axes")]
    #[test_case(&["maximized_vert"], false ; "only_vertically")]
    #[test_case(&["maximized_horz"], false ; "only_horizontally")]
    fn a_window_is_maximized_only_along_both_axes(states: &[&str], maximized: bool) {
        let sample = sample(vec![client(1, json!({ "states": states }))], json!({}));
        assert_eq!(sample.clients[0].maximized, maximized);
    }

    #[test_case(json!({ "states": ["hidden"] }) ; "a_minimized_window")]
    #[test_case(json!({ "desktop": 1 }) ; "a_window_on_another_workspace")]
    fn a_window_not_shown_has_no_bounds(state: Value) {
        let sample = sample(vec![client(1, state)], json!({}));
        assert_eq!(sample.clients[0].bounds, None);
        assert_eq!(full(&sample).windows[0].bounds, None);
    }

    #[test]
    fn strings_are_cleaned_and_cut() {
        let title = format!("Save\u{202e}\n{}", "x".repeat(2 * MAX_TITLE_CHARS));
        let sample = sample(
            vec![client(1, json!({ "title": title, "class": "a\u{7}pp" }))],
            json!({ "desktop": 1, "names": ["Workspace 1", "Mail\u{0}box"] }),
        );
        let client = &sample.clients[0];
        assert!(client.title.starts_with("Save x"));
        assert_eq!(client.title.chars().count(), MAX_TITLE_CHARS);
        assert_eq!(client.class, "a pp");
        assert_eq!(sample.workspace_name.as_deref(), Some("Mail box"));
    }

    #[test]
    fn the_cap_keeps_what_matters_most_topmost_first() {
        let mut clients: Vec<Value> = (10..40).map(|xid| client(xid, json!({}))).collect();
        clients.push(client(2, json!({ "desktop": 1 })));
        clients.push(client(
            3,
            json!({ "type": "notification", "managed": false }),
        ));
        clients.push(client(4, json!({ "states": ["modal"] })));
        clients.push(client(5, json!({ "transient_for": 6 })));
        clients.push(client(6, json!({})));
        let sample = sample(clients, json!({ "active": 5 }));
        let context = full(&sample);
        let listed: Vec<&str> = context
            .windows
            .iter()
            .map(|window| window.id.as_str())
            .collect();
        assert_eq!(context.windows.len(), MAX_WINDOWS);
        assert_eq!(context.windows_total, Some(sample.clients.len()));
        assert!(context.windows_truncated);
        let all = ids(&sample);
        let topmost_current = MAX_WINDOWS - 4;
        let mut kept: Vec<&str> = all[..topmost_current].iter().map(String::as_str).collect();
        kept.extend(all[all.len() - 4..].iter().map(String::as_str));
        assert_eq!(listed, kept);
        assert_eq!(
            context.windows[topmost_current].kind,
            Some(Kind::Notification)
        );
        assert!(context.windows[topmost_current + 1].modal);
        assert_eq!(
            context.windows[topmost_current + 2].dialog_of.as_deref(),
            all.last().map(String::as_str)
        );
    }

    #[test]
    fn the_budget_shortens_the_least_titles_before_dropping_windows() {
        let title = WIDE_CHAR.to_string().repeat(MAX_TITLE_CHARS);
        let clients = (1..)
            .take(MAX_WINDOWS)
            .map(|xid| client(xid, json!({ "title": title })))
            .collect();
        let sample = sample(clients, json!({ "active": 1 }));
        let context = full(&sample);
        assert!(serde_json::to_vec(&context).expect("serializes").len() <= MAX_DESKTOP_BYTES);
        assert_eq!(context.windows.len(), MAX_WINDOWS);
        assert_eq!(context.windows[0].title.as_deref(), Some(title.as_str()));
        let last = context.windows[MAX_WINDOWS - 1]
            .title
            .as_deref()
            .expect("titled");
        assert!(last.chars().count() < MAX_TITLE_CHARS);
        assert!(last.ends_with(CUT_MARK));
    }

    #[test]
    fn bounds_and_pointer_scale_to_the_screenshot_taken() {
        let sample = sample(
            vec![
                client(1, json!({ "bounds": [100, 200, 300, 400] })),
                client(2, json!({ "bounds": [2000, 0, 100, 100] })),
            ],
            json!({}),
        );
        let context = shown(
            &sample,
            (u32::from(WIDTH) / 2, u32::from(HEIGHT) / 2),
            false,
            None,
        );
        assert_eq!(context.windows[0].bounds, Some([50, 100, 150, 200]));
        assert_eq!(context.windows[1].bounds, None);
        assert_eq!(context.pointer, Some([320, 200]));
    }

    #[test_case(None, true ; "a_first_look")]
    #[test_case(Some(vec![]), false ; "nothing_changed")]
    #[test_case(Some(vec![Change::of(ChangeKind::Closed, None)]), true ; "something_changed")]
    fn a_compact_look_lists_every_window_only_once_something_changed(
        changes: Option<Vec<Change>>,
        whole: bool,
    ) {
        let sample = sample(
            vec![client(1, json!({})), client(2, json!({}))],
            json!({ "active": 2 }),
        );
        let tracked = Tracked {
            since: changes.as_ref().map(|_| SINCE.to_owned()),
            changes: changes.unwrap_or_default(),
            changes_truncated: false,
        };
        let context = shown(
            &sample,
            (u32::from(WIDTH), u32::from(HEIGHT)),
            true,
            Some(tracked),
        );
        assert_eq!(context.windows.len(), if whole { 2 } else { 1 });
    }

    #[test]
    fn titles_of_other_processes_are_left_out_when_scoped() {
        let sample = sample(
            vec![client(1, json!({})), client(2, json!({ "pid": OTHER_PID }))],
            json!({}),
        );
        let geometry = geometry();
        let titled = [PID];
        let view = View {
            geometry: &geometry,
            shot: (u32::from(WIDTH), u32::from(HEIGHT)),
            compact: false,
            titled: Some(&titled),
        };
        let foreign = Change {
            title: Some(TITLE.to_owned()),
            pid: Some(OTHER_PID),
            ..Change::of(ChangeKind::Opened, None)
        };
        let tracked = Tracked {
            since: Some(SINCE.to_owned()),
            changes: vec![foreign],
            changes_truncated: false,
        };
        let context = project(&sample, &ids(&sample), Some(tracked), view);
        assert_eq!(context.windows[0].title.as_deref(), Some(TITLE));
        assert_eq!(context.windows[1].title, None);
        assert_eq!(context.tracked.expect("tracked").changes[0].title, None);
    }

    #[test_case(4, Some("Workspace 1"), None ; "a_default_name")]
    #[test_case(4, Some("Mail"), Some("Mail") ; "a_name_given")]
    #[test_case(1, None, None ; "a_single_workspace")]
    fn the_workspace_is_named_only_when_named(count: u32, name: Option<&str>, shown: Option<&str>) {
        let names: Vec<&str> = name.into_iter().collect();
        let sample = sample(vec![], json!({ "desktops": count, "names": names }));
        let context = full(&sample);
        match count {
            1 => assert_eq!(context.workspace, None),
            _ => assert_eq!(context.workspace.expect("listed").name.as_deref(), shown),
        }
    }
}
