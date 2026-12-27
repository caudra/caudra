//! The live card: each device that follows a session gets a small snapshot
//! of its turn as it changes, which replaces the one before, and a last
//! push when the turn ends. Every follower gets them, whether its app holds
//! an ACP socket open or not, as an open socket proves nothing about the
//! card.

use std::collections::HashMap;
use std::future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use caudra_link::todos::TodoSummary;
use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use caudra_storage::sessions::{SessionDatabase, SessionName};
use caudra_terminal_host::status::{BlockKind, PaneState, RequestDelay};
use jiff::Timestamp;
use serde::Serialize;
use tokio::sync::Notify;
use tokio::task;
use tokio::time;
use tokio_util::sync::CancellationToken;

use super::follows::{
    Due, FollowKey, Followed, Observed, Phase, Snapshot, Step, Timing, TooManyFollows, Tracker,
    Unfollowed,
};
use super::triggers::{
    APP_URL_PREFIX, Channel, Pending, PendingDelivery, PendingKey, SESSION_SEGMENT, Subject,
    deliver, push_names, shortened,
};
use super::{LIVE_VERSION, Message, Registration, Topic, WebPush};
use crate::devices::{DeviceId, Devices};
use crate::events::{SessionStatus, StatusFeed};
use crate::link::LinkHub;
use crate::node::{SELF_NODE, SessionNames};

pub(super) const LIVE_KIND: &str = "live";
/// Short against the card's lease: a snapshot the device missed for two
/// minutes is better replaced than shown late.
pub(super) const LIVE_TTL: Duration = Duration::from_secs(120);
const MAX_LIVE_TITLE_CHARS: usize = 120;
/// What a live payload is held to, well inside the push limit, by leaving
/// out the items farthest from the focus.
pub(super) const LIVE_BUDGET_BYTES: usize = 2867;
const TOPIC_SEPARATOR: char = '\0';

/// The follows, and where the server sees their sessions.
pub(crate) struct Live {
    names: Arc<Mutex<SessionNames>>,
    tracker: Mutex<Tracker>,
    changed: Notify,
    feed: StatusFeed,
    links: Option<Arc<LinkHub>>,
    pub(super) state_dir: StateDir,
    timing: Timing,
    clock: fn() -> Timestamp,
}

impl Live {
    /// Follows that `timing` paces, their snapshots dated by `clock`.
    pub(crate) fn new(
        feed: StatusFeed,
        links: Option<Arc<LinkHub>>,
        state_dir: StateDir,
        timing: Timing,
        clock: fn() -> Timestamp,
    ) -> Self {
        Self {
            names: Arc::default(),
            tracker: Mutex::default(),
            changed: Notify::new(),
            feed,
            links,
            state_dir,
            timing,
            clock,
        }
    }

    pub(super) fn follow(&self, key: FollowKey) -> Result<u64, TooManyFollows> {
        let generation = self.tracker().follow(key, Instant::now(), (self.clock)())?;
        self.changed.notify_one();
        Ok(generation)
    }

    pub(super) fn unfollow(&self, key: &FollowKey, generation: Option<u64>) -> Unfollowed {
        let result = self.tracker().unfollow(key, generation);
        self.changed.notify_one();
        result
    }

    pub(super) fn state_dir(&self) -> &StateDir {
        &self.state_dir
    }

    pub(super) fn followed(&self, device: &DeviceId) -> Vec<Followed> {
        self.tracker().followed(device)
    }

    /// Whether `session` is open on `node`, or stored on the server's own.
    pub(super) async fn knows(&self, node: &str, session: SessionId) -> bool {
        if node != SELF_NODE {
            return self
                .linked()
                .iter()
                .any(|status| status.node == node && status.session == session && !status.offline);
        }
        if self.feed.activity(session).is_some() {
            return true;
        }
        let state_dir = self.state_dir.clone();
        let stored = task::spawn_blocking(move || {
            SessionDatabase::open_read_only_nonblocking(&state_dir)
                .and_then(|database| database.write_version(session))
        })
        .await;
        match stored {
            Ok(Ok(version)) => version.is_some(),
            Ok(Err(error)) => {
                tracing::debug!(%error, %session, "could not look up a session to follow");
                false
            }
            Err(error) => {
                tracing::debug!(%error, %session, "looking up a session to follow did not finish");
                false
            }
        }
    }

    fn step(&self, reachable: impl Fn(&DeviceId) -> bool) -> Step {
        let linked = self.linked();
        self.tracker().step(
            &self.timing,
            Instant::now(),
            (self.clock)(),
            reachable,
            |node, session| self.observe(&linked, node, session),
        )
    }

    /// A session of the server's own node that it does not host is held by
    /// a terminal, which tells what it does over its link.
    fn observe(&self, linked: &[SessionStatus], node: &str, session: SessionId) -> Observed {
        if node == SELF_NODE
            && let Some(activity) = self.feed.activity(session)
        {
            return Observed::Seen(Snapshot::of_activity(&activity));
        }
        let seen = linked
            .iter()
            .find(|status| status.node == node && status.session == session && !status.offline);
        match seen.and_then(Snapshot::of_status) {
            Some(snapshot) => Observed::Seen(snapshot),
            None if node == SELF_NODE => Observed::Closed,
            None => Observed::Unknown,
        }
    }

    fn linked(&self) -> Vec<SessionStatus> {
        self.links
            .as_deref()
            .map(LinkHub::statuses)
            .unwrap_or_default()
    }

    async fn woken(&self) {
        tokio::select! {
            () = self.feed.live_changed() => {}
            () = linked_changed(self.links.as_deref()) => {}
            () = self.changed.notified() => {}
        }
    }

    fn tracker(&self) -> MutexGuard<'_, Tracker> {
        self.tracker.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn receives_end(
        &self,
        device: &DeviceId,
        node: &str,
        session: SessionId,
        now: Instant,
    ) -> bool {
        self.tracker().receives_end(
            &FollowKey {
                device: device.clone(),
                node: node.to_owned(),
                session,
            },
            now,
        )
    }
}

async fn linked_changed(links: Option<&LinkHub>) {
    match links {
        Some(links) => links.live_changed().await,
        None => future::pending().await,
    }
}

pub(super) async fn wake_at(at: Option<Instant>) {
    match at {
        Some(at) => time::sleep_until(at.into()).await,
        None => future::pending().await,
    }
}

/// Pushes each follower's due snapshots, until the server stops.
pub(crate) struct LiveNotifier {
    live: Arc<Live>,
    push: Arc<WebPush>,
    devices: Arc<Devices>,
}

impl LiveNotifier {
    pub(crate) fn new(live: Arc<Live>, push: Arc<WebPush>, devices: Arc<Devices>) -> Self {
        Self {
            live,
            push,
            devices,
        }
    }

    pub(crate) fn start(self, stop: CancellationToken) {
        tokio::spawn(Arc::new(self).run(stop));
    }

    async fn run(self: Arc<Self>, stop: CancellationToken) {
        let pending = Pending::default();
        let mut next = None;
        loop {
            tokio::select! {
                () = self.live.woken() => {}
                () = wake_at(next) => {}
                () = stop.cancelled() => break,
            }
            let now = Timestamp::now();
            self.live.tracker().retain_devices(|device| {
                self.devices.while_signed_in(device, now, || ()).is_some()
            });
            let registrations: HashMap<DeviceId, Registration> = self
                .devices
                .push_registrations(now)
                .into_iter()
                .filter(|(_, registration)| registration.renders_live())
                .collect();
            let step = self.live.step(|device| registrations.contains_key(device));
            next = step.next;
            for due in step.due {
                let Some(registration) = registrations.get(&due.key.device).cloned() else {
                    continue;
                };
                let key = PendingKey {
                    device: due.key.device.clone(),
                    subject: Subject::Session {
                        node: due.key.node.clone(),
                        session: due.key.session,
                    },
                    channel: Channel::Live,
                };
                let delivery = PendingDelivery::start(&pending, key, &stop);
                let notifier = Arc::clone(&self);
                tokio::spawn(async move { notifier.send(due, registration, delivery).await });
            }
        }
    }

    async fn send(&self, due: Due, registration: Registration, delivery: PendingDelivery) {
        let title = self.live.title(&due.key.node, due.key.session).await;
        let payload = match encode(&due, &title) {
            Ok(payload) => payload,
            Err(error) => {
                tracing::error!(%error, session = %due.key.session, "could not encode a live push");
                return;
            }
        };
        let message = |_| {
            Some(Message {
                payload: &payload,
                ttl: LIVE_TTL,
                topic: Some(topic(&due.key.node, due.key.session)),
                urgency: due.urgency,
            })
        };
        deliver(
            &self.push,
            &self.devices,
            &due.key.device,
            &registration,
            message,
            Some(due.until),
            &delivery.stop,
        )
        .await;
    }
}

impl Live {
    /// The name for a card or alert, as the node that holds the session
    /// calls it now. A linked node's is what it last announced; the server's
    /// own is read from its store, again only as the store changed.
    pub(crate) async fn title(&self, node: &str, session: SessionId) -> SessionName {
        if node != SELF_NODE {
            return self
                .links
                .as_deref()
                .map_or(SessionName::Untitled, |links| {
                    links.session_title(node, session)
                });
        }
        let (names, state_dir) = (Arc::clone(&self.names), self.state_dir.clone());
        let read = task::spawn_blocking(move || {
            names
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .of(&state_dir, &[session])
                .remove(&session)
        })
        .await;
        match read {
            Ok(name) => name.unwrap_or_default(),
            Err(error) => {
                tracing::debug!(%error, %session, "reading a session's title did not finish");
                SessionName::Untitled
            }
        }
    }
}

/// The `Topic` a newer live push replaces an undelivered older one under,
/// apart from the session's alerts.
pub(super) fn topic(node: &str, session: SessionId) -> Topic {
    Topic::of(&format!(
        "{LIVE_KIND}{TOPIC_SEPARATOR}{node}{TOPIC_SEPARATOR}{session}"
    ))
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum LiveState {
    Working,
    Blocked,
    Ended,
}

/// What the app's live card renders.
#[derive(Serialize)]
struct LivePayload<'a> {
    v: u32,
    kind: &'static str,
    node: &'a str,
    session: String,
    #[serde(rename = "gen")]
    generation: u64,
    rev: u64,
    state: LiveState,
    reason: Option<BlockKind>,
    title: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<&'a str>,
    subagents: usize,
    shells: usize,
    todos: Option<&'a TodoSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    request: Option<&'a RequestDelay>,
    url: String,
    expires: i64,
}

/// The JSON of `due`, held to [`LIVE_BUDGET_BYTES`] by leaving out the
/// todo items farthest from the focus. The counts still cover the whole
/// list.
pub(super) fn encode(due: &Due, title: &SessionName) -> Result<Vec<u8>, serde_json::Error> {
    let (title, name) = push_names(title);
    let title = shortened(title, MAX_LIVE_TITLE_CHARS);
    let name = name.map(|name| shortened(name, MAX_LIVE_TITLE_CHARS));
    let (state, reason) = match (due.phase, due.snapshot.state) {
        (Phase::Ended, _) => (LiveState::Ended, None),
        (Phase::Running, PaneState::Blocked(kind)) => (LiveState::Blocked, kind),
        (Phase::Running, _) => (LiveState::Working, None),
    };
    let FollowKey { node, session, .. } = &due.key;
    let mut todos = due.snapshot.todos.clone();
    loop {
        let encoded = serde_json::to_vec(&LivePayload {
            v: LIVE_VERSION,
            kind: LIVE_KIND,
            node,
            session: session.to_string(),
            generation: due.generation,
            rev: due.rev,
            state,
            reason,
            title: &title,
            name: name.as_deref(),
            subagents: due.snapshot.subagents,
            shells: due.snapshot.shells,
            todos: todos.as_ref(),
            request: due.snapshot.request.as_ref(),
            url: format!("{APP_URL_PREFIX}{node}{SESSION_SEGMENT}{session}"),
            expires: due.expires,
        })?;
        if encoded.len() <= LIVE_BUDGET_BYTES
            || todos
                .as_mut()
                .and_then(TodoSummary::drop_farthest)
                .is_none()
        {
            return Ok(encoded);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::iter;
    use std::path::PathBuf;
    use std::time::Instant;

    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use caudra_link::control::ProcessKind;
    use caudra_link::todos::{MAX_LIVE_TODOS, MAX_TODO_CHARS, TodoState, TodoSummary};
    use caudra_storage::StateDir;
    use caudra_storage::id::{ItemId, SessionId};
    use caudra_storage::sessions::{SESSIONS_DB_FILE, Session, SessionDatabase, SessionName};
    use caudra_terminal_host::status::{BlockKind, PaneState, RequestDelay};
    use jiff::Timestamp;
    use serde_json::{Value, json};
    use tempfile::tempdir;
    use test_case::test_case;

    use super::{LIVE_BUDGET_BYTES, Live, encode, topic};
    use crate::devices::DeviceId;
    use crate::events::{HeldBy, SessionStatus, StatusFeed};
    use crate::node::SELF_NODE;
    use crate::push::encryption::MAX_PAYLOAD_BYTES;
    use crate::push::follows::{Due, FollowKey, Observed, Phase, Snapshot, Timing};
    use crate::push::triggers::UNTITLED;
    use crate::push::{TOPIC_BYTES, Topic, Urgency};
    use crate::sessions::tests::Message;

    const NODE: &str = "self";
    const TITLE: &str = "Fix the flaky test";
    const RENAMED: &str = "Ship the retry fix";
    const DEVICE: &str = "AQEBAQEBAQEBAQEBAQEBAQ";
    const GENERATION: u64 = 1_795_000_000_000;
    const REV: u64 = 1_795_000_000_123;
    const EXPIRES: i64 = 1_795_000_900;
    const WIDE_CHAR: char = '\u{1F600}';
    const LONG_LIST: usize = MAX_LIVE_TODOS * 2;
    const LONG_TITLE_CHARS: usize = 5000;
    const SUBAGENTS: usize = 2;
    const SHELLS: usize = 1;
    const TERMINAL_NODE: &str = "terminal-node";
    const TERMINAL_INSTANCE: &str = "terminal";
    const WAL_SIDECARS: [&str; 2] = ["-wal", "-shm"];
    const TERMINAL_PID: u32 = 42;
    const PROMPT: &str = "Why does the test fail?";
    const MODEL: &str = "anthropic/claude-test";

    fn due(phase: Phase, state: PaneState, todos: Option<TodoSummary>) -> Due {
        Due {
            key: FollowKey {
                device: DeviceId::try_from(DEVICE.to_owned()).unwrap(),
                node: NODE.to_owned(),
                session: SessionId::generate(),
            },
            generation: GENERATION,
            rev: REV,
            phase,
            snapshot: Snapshot {
                state,
                todos,
                subagents: SUBAGENTS,
                shells: SHELLS,
                request: None,
            },
            urgency: Urgency::Normal,
            expires: EXPIRES,
            until: Instant::now(),
        }
    }

    /// A session a terminal of the server's state holds, as its link tells it.
    fn in_terminal(session: SessionId, offline: bool) -> SessionStatus {
        let held_by = HeldBy {
            node: TERMINAL_NODE.to_owned(),
            instance: TERMINAL_INSTANCE.to_owned(),
            kind: ProcessKind::Tui,
            pid: TERMINAL_PID,
            tenure: 0,
        };
        SessionStatus {
            request: Some(RequestDelay::Retrying),
            ..SessionStatus::held(session, held_by, Some(PaneState::Working), offline)
                .running(Vec::new(), 0, SHELLS, Vec::new(), None, None)
                .in_local_terminal()
        }
    }

    #[test_case(false, Observed::Seen(Snapshot { state: PaneState::Working, todos: None, subagents: 0, shells: SHELLS, request: Some(RequestDelay::Retrying) }) ; "held")]
    #[test_case(true, Observed::Closed ; "after_its_terminal_went")]
    fn a_terminal_session_of_the_own_node_is_followed_through_its_link(
        offline: bool,
        expected: Observed,
    ) {
        let state = tempdir().unwrap();
        let live = Live::new(
            StatusFeed::default(),
            None,
            StateDir::from_path(state.path().to_owned()),
            Timing::STANDARD,
            Timestamp::now,
        );
        let session = SessionId::generate();

        let observed = live.observe(&[in_terminal(session, offline)], SELF_NODE, session);

        assert_eq!(observed, expected);
    }

    fn saved(state: &StateDir, session: &Session<Message, Value, Value>) {
        SessionDatabase::open_state(state)
            .unwrap()
            .save(session, None)
            .unwrap();
    }

    fn sidecars(state: &StateDir) -> [PathBuf; WAL_SIDECARS.len()] {
        WAL_SIDECARS.map(|suffix| state.path().join(format!("{SESSIONS_DB_FILE}{suffix}")))
    }

    fn sidecars_exist(state: &StateDir) -> bool {
        sidecars(state).iter().any(|sidecar| sidecar.exists())
    }

    /// Saves as a writer that then closes the store the way a store left by no
    /// one is found: checkpointed, without its WAL sidecars.
    fn saved_and_closed(state: &StateDir, session: &Session<Message, Value, Value>) {
        let mut store = SessionDatabase::open_state(state).unwrap();
        store.save(session, None).unwrap();
        store.checkpoint(true).unwrap();
        drop(store);
        for sidecar in sidecars(state) {
            fs::remove_file(sidecar).unwrap();
        }
    }

    fn prompt(text: &str) -> Message {
        serde_json::from_value(json!({
            "id": ItemId::generate().to_string(),
            "type": "user",
            "text": text,
            "origin": "turn",
        }))
        .unwrap()
    }

    /// A card pushed as a turn starts reads the session before its title is
    /// generated; the alert as the turn ends, seconds later, reads it again.
    #[test_case(&[], SessionName::Untitled ; "untitled")]
    #[test_case(&[PROMPT], SessionName::Prompt(PROMPT.into()) ; "named_by_its_first_prompt")]
    #[tokio::test]
    async fn a_title_saved_after_a_push_names_the_next_one(prompts: &[&str], before: SessionName) {
        let temp = tempdir().unwrap();
        let state = StateDir::from_path(temp.path().to_owned());
        let mut session =
            Session::<Message, Value, Value>::new(MODEL, &temp.path().to_string_lossy());
        session.replace_messages(prompts.iter().map(|text| prompt(text)).collect());
        saved(&state, &session);
        let live = Live::new(
            StatusFeed::default(),
            None,
            state.clone(),
            Timing::STANDARD,
            Timestamp::now,
        );
        let first = live.title(SELF_NODE, session.id).await;

        session.set_title(TITLE.to_owned());
        saved(&state, &session);
        let next = live.title(SELF_NODE, session.id).await;

        assert_eq!(first, before);
        assert_eq!(next, SessionName::Title(TITLE.into()));
    }

    /// The server's store is read again as it changes, whether another
    /// connection holds it open between pushes or none does.
    #[test_case(true ; "while_the_store_is_held_open")]
    #[test_case(false ; "while_nothing_holds_the_store_open")]
    #[tokio::test]
    async fn a_rename_names_the_next_push(held_open: bool) {
        let temp = tempdir().unwrap();
        let state = StateDir::from_path(temp.path().to_owned());
        let mut session =
            Session::<Message, Value, Value>::new(MODEL, &temp.path().to_string_lossy());
        session.set_title(TITLE.to_owned());
        let mut store = held_open.then(|| SessionDatabase::open_state(&state).unwrap());
        let mut save = |session: &Session<Message, Value, Value>| match &mut store {
            Some(store) => {
                store.save(session, None).unwrap();
            }
            None => saved_and_closed(&state, session),
        };
        save(&session);
        let live = Live::new(
            StatusFeed::default(),
            None,
            state.clone(),
            Timing::STANDARD,
            Timestamp::now,
        );
        assert_eq!(sidecars_exist(&state), held_open);
        let first = live.title(SELF_NODE, session.id).await;

        session.set_title(RENAMED.to_owned());
        save(&session);
        let next = live.title(SELF_NODE, session.id).await;

        assert_eq!(first, SessionName::Title(TITLE.into()));
        assert_eq!(next, SessionName::Title(RENAMED.into()));
    }

    fn list(states: &[TodoState], text: &str) -> TodoSummary {
        let items: Vec<(&str, TodoState)> = states.iter().map(|state| (text, *state)).collect();
        TodoSummary::of(&items, |(text, state)| (*text, *state))
    }

    #[test]
    fn payload_has_the_documented_shape() {
        let todos = list(
            &[
                TodoState::Completed,
                TodoState::InProgress,
                TodoState::Pending,
            ],
            TITLE,
        );
        let due = due(Phase::Running, PaneState::Working, Some(todos.clone()));
        let session = due.key.session;

        let sent: Value =
            serde_json::from_slice(&encode(&due, &SessionName::Title(TITLE.into())).unwrap())
                .unwrap();

        assert_eq!(
            sent,
            json!({
                "v": 1,
                "kind": "live",
                "node": NODE,
                "session": session.to_string(),
                "gen": GENERATION,
                "rev": REV,
                "state": "working",
                "reason": null,
                "title": TITLE,
                "subagents": SUBAGENTS,
                "shells": SHELLS,
                "todos": {
                    "items": [
                        {"text": TITLE, "status": "completed"},
                        {"text": TITLE, "status": "in_progress"},
                        {"text": TITLE, "status": "pending"},
                    ],
                    "first": 0,
                    "done": 1,
                    "total": 3,
                    "cancelled": 0,
                    "focus": 1,
                },
                "url": format!("caudra://n/{NODE}/s/{session}"),
                "expires": EXPIRES,
            })
        );
    }

    #[test_case(RequestDelay::Slow { provider: MODEL.into() }, json!({"kind": "slow", "provider": MODEL}) ; "slow")]
    #[test_case(RequestDelay::Retrying, json!({"kind": "retrying"}) ; "retrying")]
    fn payload_says_why_the_request_takes_long(delay: RequestDelay, told: Value) {
        let mut due = due(Phase::Running, PaneState::Working, None);
        due.snapshot.request = Some(delay);

        let sent: Value =
            serde_json::from_slice(&encode(&due, &SessionName::Untitled).unwrap()).unwrap();

        assert_eq!(sent["request"], told);
    }

    #[test_case(Phase::Running, PaneState::Blocked(Some(BlockKind::Permission)), "blocked", json!("permission") ; "permission")]
    #[test_case(Phase::Running, PaneState::Blocked(Some(BlockKind::Plan)), "blocked", json!("plan") ; "plan")]
    #[test_case(Phase::Running, PaneState::Blocked(Some(BlockKind::Secret)), "blocked", json!("secret") ; "secret")]
    #[test_case(Phase::Running, PaneState::Blocked(Some(BlockKind::Provider)), "blocked", json!("provider") ; "provider")]
    #[test_case(Phase::Running, PaneState::Blocked(None), "blocked", Value::Null ; "waiting")]
    #[test_case(Phase::Ended, PaneState::Idle, "ended", Value::Null ; "ended")]
    #[test_case(Phase::Ended, PaneState::Blocked(Some(BlockKind::Question)), "ended", Value::Null ; "ended_while_asking")]
    fn payload_names_the_state(phase: Phase, state: PaneState, named: &str, reason: Value) {
        let sent: Value = serde_json::from_slice(
            &encode(&due(phase, state, None), &SessionName::Prompt(TITLE.into())).unwrap(),
        )
        .unwrap();

        assert_eq!(sent["state"], named);
        assert_eq!(sent["title"], UNTITLED);
        assert_eq!(sent["name"], TITLE);
        assert_eq!(sent["reason"], reason);
        assert_eq!(sent["todos"], Value::Null);
    }

    #[test_case(0 ; "focus_at_the_start")]
    #[test_case(usize::MAX ; "largest_offset")]
    fn shrinking_a_peer_window_never_overflows(first: usize) {
        let mut summary = list(&[TodoState::Pending; MAX_LIVE_TODOS], TITLE);
        summary.first = first;
        assert!(summary.drop_farthest().is_some());
        assert_eq!(summary.items.len(), MAX_LIVE_TODOS - 1);
    }

    #[test_case(0 ; "focus_at_the_start")]
    #[test_case(LONG_LIST / 2 ; "focus_mid_list")]
    #[test_case(LONG_LIST - 1 ; "focus_at_the_end")]
    fn payload_leaves_out_far_items_to_fit(focus: usize) {
        let mut states = vec![TodoState::Completed; LONG_LIST];
        states[focus] = TodoState::InProgress;
        states[focus + 1..].fill(TodoState::Pending);
        let wide: String = iter::repeat_n(WIDE_CHAR, MAX_TODO_CHARS * 2).collect();
        let title: String = iter::repeat_n(WIDE_CHAR, LONG_TITLE_CHARS).collect();
        let todos = list(&states, &wide);

        let encoded = encode(
            &due(Phase::Running, PaneState::Working, Some(todos.clone())),
            &SessionName::Title(title),
        )
        .unwrap();

        let sent: Value = serde_json::from_slice(&encoded).unwrap();
        let told = &sent["todos"];
        let first = usize::try_from(told["first"].as_u64().unwrap()).unwrap();
        let listed = told["items"].as_array().unwrap().len();
        assert!(encoded.len() <= LIVE_BUDGET_BYTES, "{}", encoded.len());
        assert!(encoded.len() < MAX_PAYLOAD_BYTES);
        assert!(listed > 0 && listed < todos.items.len(), "{listed}");
        assert!((first..first + listed).contains(&focus));
        assert_eq!(told["total"], todos.total);
        assert_eq!(told["done"], todos.done);
        assert_eq!(told["focus"], focus);
    }

    #[test]
    fn live_topic_is_apart_from_the_alert_topic() {
        let session = SessionId::generate();

        let live = topic(NODE, session);

        assert_ne!(live, Topic::of(&session.to_string()));
        assert_ne!(live, topic(NODE, SessionId::generate()));
        assert_eq!(URL_SAFE_NO_PAD.decode(live.0).unwrap().len(), TOPIC_BYTES);
    }
}
