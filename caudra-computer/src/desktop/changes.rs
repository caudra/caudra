//! What changed among a desktop's windows since a caller last saw them: the windows of each
//! caller's last complete look, kept within bounds, compared with the windows read now, and the
//! short ids windows keep while they live.

use std::collections::{HashMap, VecDeque};
use std::time::Instant;

use caudra_storage::id::ComputerId;

use super::a11y::Bounds;
use super::windows::{Change, ChangeKind, Client, Kind, Sample, Tracked, window_id};

/// The callers of one computer whose last look is kept, the least recently looking dropped.
pub const MAX_BASELINES_PER_COMPUTER: usize = 8;
/// The windows of one computer that keep an id, the longest unseen dropped.
const MAX_IDS_PER_COMPUTER: usize = 256;
/// The most changes one answer lists.
pub const MAX_CHANGES: usize = 20;
/// How far a window moves, in percent of the screen's width or height, before it counts as moved.
const MOVED_PERCENT: i64 = 5;
const PERCENT: i64 = 100;

/// Who sees a look: an agent session, and the run of it that looks, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Viewer {
    session: String,
    run: Option<String>,
}

/// One answer that shows the windows: to whom, with which screenshot, and whether it is the
/// caller's new baseline, which only a complete answer the caller is shown may be.
pub struct Look<'a> {
    pub session: &'a str,
    pub run: Option<&'a str>,
    pub screenshot: &'a str,
    pub advance: bool,
}

/// What identifies a window while it lives: its X id, its process, and its class, so an id the
/// X server hands out again names another window.
type Identity = (u64, Option<u32>, String);

/// The windows a caller saw in its last complete look.
struct Baseline {
    viewer: Viewer,
    session: Option<String>,
    screenshot: String,
    windows: Vec<(String, Client)>,
    active: Option<String>,
    workspace: Option<u32>,
}

/// The short ids of one desktop's windows, numbered per kind and never given twice while its X
/// server lives.
#[derive(Clone, Default)]
struct Ids {
    session: Option<String>,
    numbered: HashMap<Kind, u64>,
    known: HashMap<Identity, (String, u64)>,
    looks: u64,
}

impl Ids {
    fn assign(&mut self, sample: &Sample) -> Vec<String> {
        if self.session != sample.session {
            *self = Self {
                session: sample.session.clone(),
                ..Self::default()
            };
        }
        self.looks += 1;
        let looks = self.looks;
        let mut ids = Vec::with_capacity(sample.clients.len());
        for client in &sample.clients {
            let identity = (client.xid, client.pid, client.class.clone());
            let numbered = &mut self.numbered;
            let known = self.known.entry(identity).or_insert_with(|| {
                let number = numbered.entry(client.kind).or_default();
                *number += 1;
                (window_id(client.kind, *number), looks)
            });
            known.1 = looks;
            ids.push(known.0.clone());
        }
        if !sample.truncated && !sample.moving {
            self.known.retain(|_, (_, seen)| *seen == looks);
        }
        while self.known.len() > MAX_IDS_PER_COMPUTER {
            let oldest = self
                .known
                .iter()
                .min_by_key(|(_, (_, seen))| *seen)
                .map(|(identity, _)| identity.clone());
            if let Some(oldest) = oldest {
                self.known.remove(&oldest);
            }
        }
        ids
    }
}

#[derive(Default)]
struct Watched {
    latest: Option<Instant>,
    ids: Ids,
    baselines: VecDeque<Baseline>,
}

/// The windows' ids and every caller's baseline, per computer.
#[derive(Default)]
pub struct Baselines {
    computers: HashMap<ComputerId, Watched>,
}

impl Baselines {
    /// The ids of `sample`'s windows, read from `computer` at `read_at`, and what changed since
    /// `look`'s caller last saw them. A caller without a session is told no changes. A look that
    /// may advance becomes the caller's baseline once the sample is whole, still, and no older
    /// than the one it replaces.
    pub fn look(
        &mut self,
        computer: ComputerId,
        look: Look<'_>,
        sample: &Sample,
        read_at: Instant,
    ) -> (Vec<String>, Option<Tracked>) {
        let watched = self.computers.entry(computer).or_default();
        if watched.latest.is_some_and(|latest| read_at < latest) {
            let ids = watched.ids.clone().assign(sample);
            return (ids, (!look.session.is_empty()).then(Tracked::default));
        }
        watched.latest = Some(read_at);
        let ids = watched.ids.assign(sample);
        if look.session.is_empty() {
            return (ids, None);
        }
        let viewer = Viewer {
            session: look.session.to_owned(),
            run: look.run.map(str::to_owned),
        };
        let windows: Vec<(String, Client)> =
            ids.iter().cloned().zip(sample.clients.clone()).collect();
        let at = watched
            .baselines
            .iter()
            .position(|baseline| baseline.viewer == viewer);
        let tracked = match at.map(|at| &watched.baselines[at]) {
            Some(baseline) if baseline.session == sample.session => {
                let mut changes = changes(baseline, &windows, sample);
                let changes_truncated = changes.len() > MAX_CHANGES;
                changes.truncate(MAX_CHANGES);
                Tracked {
                    since: Some(baseline.screenshot.clone()),
                    changes,
                    changes_truncated,
                }
            }
            _ => Tracked::default(),
        };
        let kept = at.and_then(|at| watched.baselines.remove(at));
        let baseline = match look.advance && !sample.truncated && !sample.moving {
            true => Some(Baseline {
                viewer,
                session: sample.session.clone(),
                screenshot: look.screenshot.to_owned(),
                active: active_id(&windows, sample),
                workspace: sample.workspace,
                windows,
            }),
            false => kept,
        };
        if let Some(baseline) = baseline {
            watched.baselines.push_back(baseline);
        }
        if watched.baselines.len() > MAX_BASELINES_PER_COMPUTER {
            watched.baselines.pop_front();
        }
        (ids, Some(tracked))
    }

    /// Forgets `computer`'s windows, once its desktop reconnected or it stopped.
    pub fn forget(&mut self, computer: ComputerId) {
        self.computers.remove(&computer);
    }
}

fn active_id(windows: &[(String, Client)], sample: &Sample) -> Option<String> {
    let active = sample.active?;
    windows
        .iter()
        .find(|(_, client)| client.xid == active)
        .map(|(id, _)| id.clone())
}

/// What changed from `baseline` to `windows`, as `sample` read them: the workspace switched,
/// windows, notifications and menus that came or went, the focus, and each window's title,
/// state and place.
fn changes(baseline: &Baseline, windows: &[(String, Client)], sample: &Sample) -> Vec<Change> {
    let before: HashMap<&str, &Client> = baseline
        .windows
        .iter()
        .map(|(id, client)| (id.as_str(), client))
        .collect();
    let now: HashMap<&str, &Client> = windows
        .iter()
        .map(|(id, client)| (id.as_str(), client))
        .collect();
    let mut changes = Vec::new();
    if let Some(workspace) = sample
        .workspace
        .filter(|_| sample.workspace != baseline.workspace)
    {
        changes.push(Change {
            workspace: Some(workspace),
            ..Change::of(ChangeKind::Workspace, None)
        });
    }
    let mut opened = Vec::new();
    for (id, client) in windows {
        if before.contains_key(id.as_str()) {
            continue;
        }
        let change = match client.kind {
            Kind::Window => {
                opened.push(id.as_str());
                named(ChangeKind::Opened, id, client)
            }
            Kind::Notification => Change::of(ChangeKind::Notification, Some(id.clone())),
            Kind::Menu => Change::of(ChangeKind::Menu, Some(id.clone())),
        };
        changes.push(change);
    }
    for (id, client) in &baseline.windows {
        if sample.truncated || sample.moving || now.contains_key(id.as_str()) {
            continue;
        }
        match client.kind {
            Kind::Window => changes.push(named(ChangeKind::Closed, id, client)),
            Kind::Menu => changes.push(Change {
                closed: true,
                ..Change::of(ChangeKind::Menu, Some(id.clone()))
            }),
            Kind::Notification => {}
        }
    }
    let active = active_id(windows, sample);
    if let Some(active) = active
        .filter(|active| baseline.active.as_ref() != Some(active))
        .filter(|active| !opened.contains(&active.as_str()))
    {
        changes.push(Change {
            from: baseline.active.clone(),
            ..Change::of(ChangeKind::Focused, Some(active.clone()))
        });
    }
    for (id, client) in windows {
        let Some(old) = before
            .get(id.as_str())
            .filter(|_| client.kind == Kind::Window)
        else {
            continue;
        };
        if old.title != client.title {
            changes.push(Change {
                from_title: Some(old.title.clone()).filter(|title| !title.is_empty()),
                ..named(ChangeKind::Retitled, id, client)
            });
        }
        let flipped = [
            (
                old.minimized,
                client.minimized,
                ChangeKind::Minimized,
                ChangeKind::Restored,
            ),
            (
                old.maximized,
                client.maximized,
                ChangeKind::Maximized,
                ChangeKind::Unmaximized,
            ),
        ];
        for (was, is, on, off) in flipped {
            if was != is {
                changes.push(Change::of(if is { on } else { off }, Some(id.clone())));
            }
        }
        if client.fullscreen && !old.fullscreen {
            changes.push(Change::of(ChangeKind::Fullscreen, Some(id.clone())));
        }
        if let (Some(was), Some(is)) = (old.bounds, client.bounds)
            && moved(&was, &is, sample.size)
        {
            changes.push(Change::of(ChangeKind::Moved, Some(id.clone())));
        }
    }
    changes
}

/// A change of window `id` that names its title and application.
fn named(change: ChangeKind, id: &str, client: &Client) -> Change {
    Change {
        title: Some(client.title.clone()).filter(|title| !title.is_empty()),
        app: Some(client.class.clone()).filter(|class| !class.is_empty()),
        pid: client.pid,
        ..Change::of(change, Some(id.to_owned()))
    }
}

/// Whether a window went from `was` to `is` by more than [`MOVED_PERCENT`] of a screen of `size`
/// along either axis, in place or in size.
fn moved(was: &Bounds, is: &Bounds, (width, height): (u16, u16)) -> bool {
    let past = |delta: i64, side: u16| delta.abs() * PERCENT > i64::from(side) * MOVED_PERCENT;
    past(is.x - was.x, width)
        || past(is.width - was.width, width)
        || past(is.y - was.y, height)
        || past(is.height - was.height, height)
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;
    use std::time::{Duration, Instant};

    use caudra_storage::id::ComputerId;
    use test_case::test_case;

    use super::{Baselines, Look, MAX_BASELINES_PER_COMPUTER, MAX_CHANGES};
    use crate::desktop::a11y::Bounds;
    use crate::desktop::windows::{Change, ChangeKind, Client, Kind, Sample, Tracked};

    const SESSION: &str = "session-1";
    const OTHER_SESSION: &str = "session-2";
    const RUN: &str = "run-1";
    const X_SESSION: &str = "0123456789abcdef";
    const OTHER_X_SESSION: &str = "fedcba9876543210";
    const FIRST_SHOT: &str = "s_1";
    const SECOND_SHOT: &str = "s_2";
    const PID: u32 = 155;
    const CLASS: &str = "mousepad";
    const TITLE: &str = "notes.txt - Mousepad";
    const OTHER_TITLE: &str = "todo.txt - Mousepad";
    const WIDTH: u16 = 1280;
    const HEIGHT: u16 = 800;
    const NOTIFICATION: u64 = 50;
    const MENU: u64 = 60;

    static COMPUTER: LazyLock<ComputerId> = LazyLock::new(ComputerId::generate);

    fn client(xid: u64, kind: Kind) -> Client {
        Client {
            xid,
            pid: Some(PID),
            title: TITLE.to_owned(),
            class: CLASS.to_owned(),
            kind,
            minimized: false,
            maximized: false,
            fullscreen: false,
            modal: false,
            attention: false,
            transient_for: None,
            workspace: Some(0),
            bounds: Some(Bounds {
                x: 100,
                y: 100,
                width: 400,
                height: 300,
            }),
        }
    }

    fn base() -> Sample {
        Sample {
            session: Some(X_SESSION.to_owned()),
            size: (WIDTH, HEIGHT),
            pointer: None,
            workspace: Some(0),
            workspaces: Some(4),
            workspace_name: None,
            active: Some(1),
            clients: vec![client(1, Kind::Window), client(2, Kind::Window)],
            truncated: false,
            moving: false,
        }
    }

    fn look<'a>(session: &'a str, run: Option<&'a str>, screenshot: &'a str) -> Look<'a> {
        Look {
            session,
            run,
            screenshot,
            advance: true,
        }
    }

    fn tracked(baselines: &mut Baselines, look: Look<'_>, sample: &Sample, at: Instant) -> Tracked {
        let (_, tracked) = baselines.look(*COMPUTER, look, sample, at);
        tracked.expect("tracked")
    }

    fn after(edit: fn(&mut Sample)) -> Vec<Change> {
        let mut baselines = Baselines::default();
        let start = Instant::now();
        tracked(
            &mut baselines,
            look(SESSION, None, FIRST_SHOT),
            &base(),
            start,
        );
        let mut sample = base();
        edit(&mut sample);
        let tracked = tracked(
            &mut baselines,
            look(SESSION, None, SECOND_SHOT),
            &sample,
            start,
        );
        assert_eq!(tracked.since.as_deref(), Some(FIRST_SHOT));
        tracked.changes
    }

    fn kinds(changes: &[Change]) -> Vec<(ChangeKind, Option<&str>)> {
        changes
            .iter()
            .map(|change| (change.change, change.window.as_deref()))
            .collect()
    }

    fn open_third(sample: &mut Sample) {
        sample.clients.insert(0, client(3, Kind::Window));
    }

    fn open_third_active(sample: &mut Sample) {
        open_third(sample);
        sample.active = Some(3);
    }

    fn close_second(sample: &mut Sample) {
        sample.clients.pop();
    }

    fn focus_second(sample: &mut Sample) {
        sample.active = Some(2);
    }

    fn retitle_first(sample: &mut Sample) {
        sample.clients[0].title = OTHER_TITLE.to_owned();
    }

    fn minimize_second(sample: &mut Sample) {
        sample.clients[1].minimized = true;
    }

    fn maximize_second(sample: &mut Sample) {
        sample.clients[1].maximized = true;
    }

    fn fullscreen_second(sample: &mut Sample) {
        sample.clients[1].fullscreen = true;
    }

    fn switch_workspace(sample: &mut Sample) {
        sample.workspace = Some(1);
    }

    fn notify(sample: &mut Sample) {
        sample
            .clients
            .insert(0, client(NOTIFICATION, Kind::Notification));
    }

    fn open_menu(sample: &mut Sample) {
        sample.clients.insert(0, client(MENU, Kind::Menu));
    }

    fn move_far(sample: &mut Sample) {
        if let Some(bounds) = sample.clients[1].bounds.as_mut() {
            bounds.x += i64::from(WIDTH) / 10;
        }
    }

    fn move_near(sample: &mut Sample) {
        if let Some(bounds) = sample.clients[1].bounds.as_mut() {
            bounds.x += 1;
        }
    }

    fn retitle_and_reuse_xid(sample: &mut Sample) {
        sample.clients[1].pid = Some(PID + 1);
        sample.clients[1].title = OTHER_TITLE.to_owned();
    }

    #[test_case(open_third, &[(ChangeKind::Opened, Some("w3"))] ; "opened")]
    #[test_case(open_third_active, &[(ChangeKind::Opened, Some("w3"))] ; "opened_and_focused")]
    #[test_case(close_second, &[(ChangeKind::Closed, Some("w2"))] ; "closed")]
    #[test_case(focus_second, &[(ChangeKind::Focused, Some("w2"))] ; "focused")]
    #[test_case(retitle_first, &[(ChangeKind::Retitled, Some("w1"))] ; "retitled")]
    #[test_case(minimize_second, &[(ChangeKind::Minimized, Some("w2"))] ; "minimized")]
    #[test_case(maximize_second, &[(ChangeKind::Maximized, Some("w2"))] ; "maximized")]
    #[test_case(fullscreen_second, &[(ChangeKind::Fullscreen, Some("w2"))] ; "fullscreen")]
    #[test_case(switch_workspace, &[(ChangeKind::Workspace, None)] ; "workspace")]
    #[test_case(notify, &[(ChangeKind::Notification, Some("n1"))] ; "notification")]
    #[test_case(open_menu, &[(ChangeKind::Menu, Some("m1"))] ; "menu")]
    #[test_case(move_far, &[(ChangeKind::Moved, Some("w2"))] ; "moved")]
    #[test_case(move_near, &[] ; "barely_moved")]
    #[test_case(
        retitle_and_reuse_xid,
        &[(ChangeKind::Opened, Some("w3")), (ChangeKind::Closed, Some("w2"))] ;
        "an_x_id_reused_by_another_process"
    )]
    fn a_change_is_told(edit: fn(&mut Sample), told: &[(ChangeKind, Option<&str>)]) {
        assert_eq!(kinds(&after(edit)), told);
    }

    #[test_case(minimize_second, ChangeKind::Restored ; "restored")]
    #[test_case(maximize_second, ChangeKind::Unmaximized ; "unmaximized")]
    fn undoing_a_state_is_told(edit: fn(&mut Sample), told: ChangeKind) {
        let mut baselines = Baselines::default();
        let start = Instant::now();
        let mut before = base();
        edit(&mut before);
        tracked(
            &mut baselines,
            look(SESSION, None, FIRST_SHOT),
            &before,
            start,
        );
        let changes = tracked(
            &mut baselines,
            look(SESSION, None, SECOND_SHOT),
            &base(),
            start,
        )
        .changes;
        assert_eq!(kinds(&changes), [(told, Some("w2"))]);
    }

    #[test]
    fn a_change_names_what_the_list_does_not() {
        let opened = &after(open_third)[0];
        assert_eq!(
            (opened.title.as_deref(), opened.app.as_deref()),
            (Some(TITLE), Some(CLASS))
        );
        let focused = &after(focus_second)[0];
        assert_eq!(
            (focused.from.as_deref(), focused.title.as_deref()),
            (Some("w1"), None)
        );
        let retitled = &after(retitle_first)[0];
        assert_eq!(
            (retitled.title.as_deref(), retitled.from_title.as_deref()),
            (Some(OTHER_TITLE), Some(TITLE))
        );
        assert_eq!(after(switch_workspace)[0].workspace, Some(1));
    }

    #[test_case(Kind::Notification, &[] ; "a_notification_closing_is_not_told")]
    #[test_case(Kind::Menu, &[(ChangeKind::Menu, Some("m1"))] ; "a_menu_closing_is")]
    fn a_popup_closing(kind: Kind, told: &[(ChangeKind, Option<&str>)]) {
        let mut baselines = Baselines::default();
        let start = Instant::now();
        let mut before = base();
        before.clients.insert(0, client(NOTIFICATION, kind));
        tracked(
            &mut baselines,
            look(SESSION, None, FIRST_SHOT),
            &before,
            start,
        );
        let changes = tracked(
            &mut baselines,
            look(SESSION, None, SECOND_SHOT),
            &base(),
            start,
        )
        .changes;
        assert_eq!(kinds(&changes), told);
        assert!(changes.iter().all(|change| change.closed));
    }

    #[test]
    fn a_first_look_has_nothing_to_compare() {
        let tracked = tracked(
            &mut Baselines::default(),
            look(SESSION, None, FIRST_SHOT),
            &base(),
            Instant::now(),
        );
        assert_eq!(tracked, Tracked::default());
    }

    #[test]
    fn a_caller_without_a_session_is_told_no_changes() {
        let mut baselines = Baselines::default();
        let (ids, tracked) = baselines.look(
            *COMPUTER,
            look("", None, FIRST_SHOT),
            &base(),
            Instant::now(),
        );
        assert_eq!(ids, ["w1", "w2"]);
        assert_eq!(tracked, None);
    }

    #[test]
    fn a_restarted_desktop_starts_over() {
        let mut baselines = Baselines::default();
        let start = Instant::now();
        tracked(
            &mut baselines,
            look(SESSION, None, FIRST_SHOT),
            &base(),
            start,
        );
        let mut restarted = base();
        restarted.session = Some(OTHER_X_SESSION.to_owned());
        restarted.clients.pop();
        let tracked = tracked(
            &mut baselines,
            look(SESSION, None, SECOND_SHOT),
            &restarted,
            start,
        );
        assert_eq!(tracked, Tracked::default());
    }

    #[test_case(OTHER_SESSION, None ; "another_session")]
    #[test_case(SESSION, Some(RUN) ; "a_run_of_the_session")]
    fn callers_keep_their_own_baselines(session: &str, run: Option<&str>) {
        let mut baselines = Baselines::default();
        let start = Instant::now();
        tracked(
            &mut baselines,
            look(SESSION, None, FIRST_SHOT),
            &base(),
            start,
        );
        let mut closed = base();
        close_second(&mut closed);
        tracked(
            &mut baselines,
            look(session, run, SECOND_SHOT),
            &closed,
            start,
        );
        let mine = tracked(
            &mut baselines,
            look(SESSION, None, SECOND_SHOT),
            &closed,
            start,
        );
        assert_eq!(kinds(&mine.changes), [(ChangeKind::Closed, Some("w2"))]);
    }

    #[test_case(|look: &mut Look<'_>, _: &mut Sample| look.advance = false ; "a_look_that_may_not_advance")]
    #[test_case(|_: &mut Look<'_>, sample: &mut Sample| sample.moving = true ; "a_moving_sample")]
    #[test_case(|_: &mut Look<'_>, sample: &mut Sample| sample.truncated = true ; "a_truncated_sample")]
    fn the_baseline_stays(edit: fn(&mut Look<'_>, &mut Sample)) {
        let mut baselines = Baselines::default();
        let start = Instant::now();
        tracked(
            &mut baselines,
            look(SESSION, None, FIRST_SHOT),
            &base(),
            start,
        );
        let mut opened = base();
        open_third(&mut opened);
        let mut second = look(SESSION, None, SECOND_SHOT);
        edit(&mut second, &mut opened);
        tracked(&mut baselines, second, &opened, start);
        let again = tracked(
            &mut baselines,
            look(SESSION, None, SECOND_SHOT),
            &base(),
            start,
        );
        assert_eq!(again.since.as_deref(), Some(FIRST_SHOT));
        assert_eq!(again.changes, []);
    }

    #[test_case(true, false ; "truncated")]
    #[test_case(false, true ; "moving")]
    fn a_partial_sample_cannot_close_a_window_or_menu(truncated: bool, moving: bool) {
        let mut baselines = Baselines::default();
        let start = Instant::now();
        let mut sample = base();
        sample.clients.push(client(MENU, Kind::Menu));
        tracked(
            &mut baselines,
            look(SESSION, None, FIRST_SHOT),
            &sample,
            start,
        );
        sample.clients.truncate(1);
        sample.truncated = truncated;
        sample.moving = moving;
        let partial = tracked(
            &mut baselines,
            look(SESSION, None, SECOND_SHOT),
            &sample,
            start,
        );
        assert!(partial.changes.is_empty());
        sample.truncated = false;
        sample.moving = false;
        let complete = tracked(
            &mut baselines,
            look(SESSION, None, SECOND_SHOT),
            &sample,
            start,
        );
        assert_eq!(
            kinds(&complete.changes),
            [
                (ChangeKind::Closed, Some("w2")),
                (ChangeKind::Menu, Some("m1"))
            ]
        );
        assert!(complete.changes[1].closed);
    }

    #[test_case(X_SESSION ; "same_desktop")]
    #[test_case(OTHER_X_SESSION ; "previous_desktop")]
    fn a_stale_sample_cannot_reset_or_allocate_ids(session: &str) {
        let mut baselines = Baselines::default();
        let start = Instant::now();
        let later = start + Duration::from_secs(1);
        let mut current = base();
        tracked(
            &mut baselines,
            look(SESSION, None, FIRST_SHOT),
            &current,
            later,
        );
        close_second(&mut current);
        tracked(
            &mut baselines,
            look(SESSION, None, SECOND_SHOT),
            &current,
            later,
        );
        let mut stale = base();
        stale.session = Some(session.to_owned());
        let old = tracked(
            &mut baselines,
            look(OTHER_SESSION, None, FIRST_SHOT),
            &stale,
            start,
        );
        assert_eq!(old, Tracked::default());
        open_third(&mut current);
        let (ids, _) = baselines.look(*COMPUTER, look(SESSION, None, SECOND_SHOT), &current, later);
        assert_eq!(ids, ["w3", "w1"]);
    }

    #[test]
    fn an_older_sample_never_replaces_a_newer_baseline() {
        let mut baselines = Baselines::default();
        let start = Instant::now();
        let later = start + Duration::from_secs(1);
        tracked(
            &mut baselines,
            look(SESSION, None, FIRST_SHOT),
            &base(),
            later,
        );
        let mut closed = base();
        close_second(&mut closed);
        let stale = tracked(
            &mut baselines,
            look(SESSION, None, SECOND_SHOT),
            &closed,
            start,
        );
        assert_eq!(stale, Tracked::default());
        let again = tracked(
            &mut baselines,
            look(SESSION, None, SECOND_SHOT),
            &base(),
            later,
        );
        assert_eq!(again.since.as_deref(), Some(FIRST_SHOT));
    }

    #[test]
    fn the_least_recent_caller_is_forgotten() {
        let mut baselines = Baselines::default();
        let start = Instant::now();
        let sessions: Vec<String> = (0..=MAX_BASELINES_PER_COMPUTER)
            .map(|n| format!("session-{n}"))
            .collect();
        for session in &sessions {
            tracked(
                &mut baselines,
                look(session, None, FIRST_SHOT),
                &base(),
                start,
            );
        }
        let first = tracked(
            &mut baselines,
            look(&sessions[0], None, SECOND_SHOT),
            &base(),
            start,
        );
        assert_eq!(first.since, None);
        let last = sessions.last().expect("sessions");
        let newest = tracked(
            &mut baselines,
            look(last, None, SECOND_SHOT),
            &base(),
            start,
        );
        assert_eq!(newest.since.as_deref(), Some(FIRST_SHOT));
    }

    #[test]
    fn many_changes_are_cut() {
        let mut baselines = Baselines::default();
        let start = Instant::now();
        tracked(
            &mut baselines,
            look(SESSION, None, FIRST_SHOT),
            &base(),
            start,
        );
        let mut crowded = base();
        crowded.clients.extend(
            (10..)
                .take(MAX_CHANGES + 1)
                .map(|xid| client(xid, Kind::Window)),
        );
        let tracked = tracked(
            &mut baselines,
            look(SESSION, None, SECOND_SHOT),
            &crowded,
            start,
        );
        assert_eq!(tracked.changes.len(), MAX_CHANGES);
        assert!(tracked.changes_truncated);
    }

    #[test]
    fn ids_retired_are_never_given_again() {
        let mut baselines = Baselines::default();
        let start = Instant::now();
        let mut closed = base();
        close_second(&mut closed);
        tracked(
            &mut baselines,
            look(SESSION, None, FIRST_SHOT),
            &base(),
            start,
        );
        tracked(
            &mut baselines,
            look(SESSION, None, SECOND_SHOT),
            &closed,
            start,
        );
        let (ids, _) = baselines.look(*COMPUTER, look(SESSION, None, SECOND_SHOT), &base(), start);
        assert_eq!(ids, ["w1", "w3"]);
    }
}
