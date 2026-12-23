//! Which devices follow which sessions for the live card, and when each
//! follower is due its next snapshot. Kept in memory: a restart drops every
//! follow, and a card shown then runs out at its expiry.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use caudra_link::todos::TodoSummary;
use caudra_storage::id::SessionId;
use caudra_terminal_host::status::{PaneState, RequestDelay};
use jiff::Timestamp;
use thiserror::Error;

use super::Urgency;
use crate::devices::DeviceId;
use crate::events::{Activity, SessionStatus};

/// The most sessions one device follows at once.
pub(crate) const MAX_FOLLOWS: usize = 8;

/// How the live card's pushes are paced.
#[derive(Clone, Debug)]
pub(crate) struct Timing {
    /// The least time between two live pushes to one device.
    pub spacing: Duration,
    /// How long a session rests after its turn before its follow ends, so
    /// a queued turn that starts meanwhile carries the card on.
    pub end_grace: Duration,
    /// How long a follow waits for its turn to start.
    pub start_window: Duration,
    /// How long a card shows a snapshot no newer one replaced.
    pub lease: Duration,
    /// How often a quiet turn's snapshot is sent again, inside its lease.
    pub renew: Duration,
}

impl Timing {
    pub(crate) const STANDARD: Self = Self {
        spacing: Duration::from_secs(3),
        end_grace: Duration::from_secs(3),
        start_window: Duration::from_secs(2 * 60),
        lease: Duration::from_secs(15 * 60),
        renew: Duration::from_secs(10 * 60),
    };
}

/// One device following one session.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct FollowKey {
    pub device: DeviceId,
    pub node: String,
    pub session: SessionId,
}

/// What a card shows of a session. A change to any of it is sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Snapshot {
    pub state: PaneState,
    pub todos: Option<TodoSummary>,
    pub subagents: usize,
    pub shells: usize,
    pub request: Option<RequestDelay>,
}

impl Snapshot {
    pub(crate) fn of_activity(activity: &Activity) -> Self {
        Self {
            state: activity.state,
            todos: activity.todos.clone(),
            subagents: activity.subagents.len() + activity.more,
            shells: activity.shells,
            request: activity.request.clone(),
        }
    }

    /// `None` for a session whose holder does not say what it does.
    pub(crate) fn of_status(status: &SessionStatus) -> Option<Self> {
        Some(Self {
            state: status.state?,
            todos: status.todos.clone(),
            subagents: status.subagents.len().saturating_add(status.more),
            shells: status.shells.unwrap_or_default(),
            request: status.request.clone(),
        })
    }

    /// Whether the agent is not finished: its turn runs, or it rests with
    /// subagents or shells still running.
    fn busy(&self) -> bool {
        match self.state {
            PaneState::Working | PaneState::Blocked(_) => true,
            PaneState::Idle | PaneState::Done => self.subagents > 0 || self.shells > 0,
            PaneState::Error => false,
        }
    }
}

/// What the server sees of a followed session now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Observed {
    Seen(Snapshot),
    /// The server hosts the session no longer, so its turn is over.
    Closed,
    /// The node holding it is offline, or does not say what it does: the
    /// card is left to go stale and run out.
    Unknown,
}

#[derive(Debug, Error)]
#[error("a device follows at most {MAX_FOLLOWS} sessions at once")]
pub(crate) struct TooManyFollows;

/// What a conditional unfollow did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unfollowed {
    Removed,
    Absent,
    /// A newer follow than the generation named holds the session.
    Newer,
}

/// A follow as its device lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Followed {
    pub node: String,
    pub session: SessionId,
    pub generation: u64,
}

/// Whether a card shows the turn or tells it ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    Running,
    Ended,
}

/// One snapshot due to one follower.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Due {
    pub key: FollowKey,
    pub generation: u64,
    pub rev: u64,
    pub phase: Phase,
    pub snapshot: Snapshot,
    pub urgency: Urgency,
    /// When the card stops showing it, in Unix seconds.
    pub expires: i64,
    /// When the push service stops trying to deliver it.
    pub until: Instant,
}

/// What one pass over the follows found due, and when the next is.
#[derive(Debug, Default)]
pub(crate) struct Step {
    pub due: Vec<Due>,
    pub next: Option<Instant>,
}

impl Step {
    fn wake_at(&mut self, at: Instant) {
        self.next = Some(self.next.map_or(at, |next| next.min(at)));
    }
}

enum Turn {
    /// Nothing seen working since the follow began.
    Waiting,
    Started {
        latest: Snapshot,
        /// When the session stopped working, while it has not started
        /// again.
        resting_since: Option<Instant>,
    },
}

struct Shown {
    snapshot: Snapshot,
    at: Instant,
}

struct Follow {
    generation: u64,
    created: Instant,
    turn: Turn,
    shown: Option<Shown>,
}

/// What one follow asks to send.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Want {
    Snapshot,
    End,
}

/// A follow that asks to send, and what orders it among its device's.
struct Wanted {
    want: Want,
    shown_at: Option<Instant>,
    generation: u64,
    key: FollowKey,
}

/// The follows and their pacing.
#[derive(Default)]
pub(crate) struct Tracker {
    follows: HashMap<FollowKey, Follow>,
    ended: HashMap<FollowKey, (u64, Instant)>,
    last_sent: HashMap<DeviceId, Instant>,
    generation: u64,
    rev: u64,
}

/// A number above `last` and at least the wall clock's milliseconds, so it
/// stays ordered across restarts unless the clock goes back.
fn next_number(last: u64, wall: Timestamp) -> u64 {
    let millis = u64::try_from(wall.as_millisecond()).unwrap_or_default();
    last.saturating_add(1).max(millis)
}

impl Tracker {
    pub(super) fn receives_end(&self, key: &FollowKey, now: Instant) -> bool {
        self.follows.contains_key(key) || self.ended.get(key).is_some_and(|(_, until)| now < *until)
    }
    /// Starts or restarts `key`'s follow under a new generation.
    pub(crate) fn follow(
        &mut self,
        key: FollowKey,
        now: Instant,
        wall: Timestamp,
    ) -> Result<u64, TooManyFollows> {
        let held = self
            .follows
            .keys()
            .filter(|held| held.device == key.device && **held != key)
            .count();
        if held >= MAX_FOLLOWS {
            return Err(TooManyFollows);
        }
        self.generation = next_number(self.generation, wall);
        self.ended.remove(&key);
        self.follows.insert(
            key,
            Follow {
                generation: self.generation,
                created: now,
                turn: Turn::Waiting,
                shown: None,
            },
        );
        Ok(self.generation)
    }

    /// Ends `key`'s follow, only that of `generation` when it names one.
    pub(crate) fn unfollow(&mut self, key: &FollowKey, generation: Option<u64>) -> Unfollowed {
        if self
            .ended
            .get(key)
            .is_some_and(|(ended, _)| generation.is_none_or(|g| g == *ended))
        {
            self.ended.remove(key);
        }
        match self.follows.get(key) {
            None => Unfollowed::Absent,
            Some(follow) if generation.is_some_and(|wanted| wanted != follow.generation) => {
                Unfollowed::Newer
            }
            Some(_) => {
                self.follows.remove(key);
                Unfollowed::Removed
            }
        }
    }

    pub(crate) fn followed(&self, device: &DeviceId) -> Vec<Followed> {
        let mut followed: Vec<_> = self
            .follows
            .iter()
            .filter(|(key, _)| key.device == *device)
            .map(|(key, follow)| Followed {
                node: key.node.clone(),
                session: key.session,
                generation: follow.generation,
            })
            .collect();
        followed.sort_by_key(|followed| followed.generation);
        followed
    }

    /// Drops the follows of each device `keep` refuses, as one signed out.
    pub(crate) fn retain_devices(&mut self, keep: impl Fn(&DeviceId) -> bool) {
        self.follows.retain(|key, _| keep(&key.device));
        self.ended.retain(|key, _| keep(&key.device));
        self.last_sent.retain(|device, _| keep(device));
    }

    /// Looks at each followed session, ends the follows whose turn is over,
    /// and picks at most one snapshot per device that `reachable` admits,
    /// spaced as `timing` says. Ends go first, then the follow shown
    /// longest ago.
    pub(crate) fn step(
        &mut self,
        timing: &Timing,
        now: Instant,
        wall: Timestamp,
        reachable: impl Fn(&DeviceId) -> bool,
        mut observe: impl FnMut(&str, SessionId) -> Observed,
    ) -> Step {
        let mut step = Step::default();
        let mut wants: HashMap<DeviceId, Vec<Wanted>> = HashMap::new();
        let mut dropped = Vec::new();
        for (key, follow) in &mut self.follows {
            let observed = observe(&key.node, key.session);
            let Some(want) = follow.want(observed, timing, now, &mut step) else {
                if follow.lapsed(timing, now, &mut step) {
                    dropped.push(key.clone());
                }
                continue;
            };
            if !reachable(&key.device) {
                if want == Want::End {
                    dropped.push(key.clone());
                }
                continue;
            }
            wants.entry(key.device.clone()).or_default().push(Wanted {
                want,
                shown_at: follow.shown.as_ref().map(|shown| shown.at),
                generation: follow.generation,
                key: key.clone(),
            });
        }
        for key in dropped {
            self.follows.remove(&key);
        }
        for (device, mut wanted) in wants {
            if let Some(slot) = self
                .last_sent
                .get(&device)
                .map(|sent| *sent + timing.spacing)
                .filter(|slot| now < *slot)
            {
                step.wake_at(slot);
                continue;
            }
            wanted.sort_by_key(|wanted| (Reverse(wanted.want), wanted.shown_at, wanted.generation));
            let Wanted { want, key, .. } = wanted.swap_remove(0);
            if !wanted.is_empty() {
                step.wake_at(now + timing.spacing);
            }
            self.last_sent.insert(device, now);
            if let Some(due) = self.send(key, want, timing, now, wall) {
                step.due.push(due);
            }
        }
        self.ended.retain(|_, (_, until)| {
            if now >= *until {
                return false;
            }
            step.wake_at(*until);
            true
        });
        step
    }

    fn send(
        &mut self,
        key: FollowKey,
        want: Want,
        timing: &Timing,
        now: Instant,
        wall: Timestamp,
    ) -> Option<Due> {
        let follow = self.follows.get_mut(&key)?;
        let Turn::Started { latest, .. } = &follow.turn else {
            return None;
        };
        let snapshot = latest.clone();
        let (phase, urgency) = match want {
            Want::End => (Phase::Ended, Urgency::High),
            Want::Snapshot
                if follow
                    .shown
                    .as_ref()
                    .is_some_and(|shown| shown.snapshot == snapshot) =>
            {
                (Phase::Running, Urgency::Normal)
            }
            Want::Snapshot => (Phase::Running, Urgency::High),
        };
        let generation = follow.generation;
        follow.shown = Some(Shown {
            snapshot: snapshot.clone(),
            at: now,
        });
        if want == Want::End {
            self.follows.remove(&key);
            self.ended
                .insert(key.clone(), (generation, now + timing.end_grace));
        }
        self.rev = next_number(self.rev, wall);
        Some(Due {
            key,
            generation,
            rev: self.rev,
            phase,
            snapshot,
            urgency,
            expires: wall
                .as_second()
                .saturating_add_unsigned(timing.lease.as_secs()),
            until: now + timing.lease,
        })
    }
}

impl Follow {
    /// Takes in `observed` and says what the follow wants sent, noting in
    /// `step` when it next may.
    fn want(
        &mut self,
        observed: Observed,
        timing: &Timing,
        now: Instant,
        step: &mut Step,
    ) -> Option<Want> {
        match (observed, &mut self.turn) {
            (Observed::Seen(snapshot), turn) if snapshot.busy() => {
                *turn = Turn::Started {
                    latest: snapshot,
                    resting_since: None,
                };
            }
            (
                Observed::Seen(snapshot),
                Turn::Started {
                    latest,
                    resting_since,
                },
            ) => {
                *latest = snapshot;
                resting_since.get_or_insert(now);
            }
            (Observed::Closed, Turn::Started { resting_since, .. }) => {
                resting_since.get_or_insert(now);
            }
            (Observed::Unknown, _) | (_, Turn::Waiting) => return None,
        }
        let Turn::Started {
            latest,
            resting_since,
        } = &self.turn
        else {
            return None;
        };
        if let Some(since) = resting_since {
            let ends_at = *since + timing.end_grace;
            if now < ends_at {
                step.wake_at(ends_at);
                return None;
            }
            return self.shown.is_some().then_some(Want::End);
        }
        match &self.shown {
            Some(shown) if shown.snapshot == *latest => {
                let renew_at = shown.at + timing.renew;
                if now < renew_at {
                    step.wake_at(renew_at);
                    return None;
                }
                Some(Want::Snapshot)
            }
            _ => Some(Want::Snapshot),
        }
    }

    /// Whether the follow is over with nothing to send: its turn never
    /// started in time, it ended before any card showed, or its session
    /// went out of sight for as long as a card lasts.
    fn lapsed(&self, timing: &Timing, now: Instant, step: &mut Step) -> bool {
        let lapses_at = match (&self.turn, &self.shown) {
            (Turn::Waiting, _) => self.created + timing.start_window,
            (Turn::Started { resting_since, .. }, None)
                if resting_since.is_some_and(|since| now >= since + timing.end_grace) =>
            {
                return true;
            }
            (Turn::Started { .. }, shown) => {
                shown.as_ref().map_or(self.created, |shown| shown.at) + timing.lease
            }
        };
        if now >= lapses_at {
            return true;
        }
        step.wake_at(lapses_at);
        false
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use caudra_link::todos::{TodoState, TodoSummary};
    use caudra_storage::id::SessionId;
    use caudra_terminal_host::status::{BlockKind, PaneState};
    use jiff::Timestamp;
    use test_case::test_case;

    use super::{
        Due, FollowKey, MAX_FOLLOWS, Observed, Phase, Snapshot, Step, Timing, Tracker, Unfollowed,
    };
    use crate::devices::DeviceId;
    use crate::push::Urgency;

    const NODE: &str = "self";
    const DEVICE_BYTES: usize = 16;
    const ONE_DEVICE: u8 = 1;
    const OTHER_DEVICE: u8 = 2;
    const WALL_SECONDS: i64 = 1_795_000_000;
    const WALL_MILLIS: u64 = 1_795_000_000_000;
    const TIMING: Timing = Timing::STANDARD;
    const TICK: Duration = Duration::from_millis(1);
    const STEP_TEXT: &str = "step";
    const TODOS: usize = 3;

    fn device(fill: u8) -> DeviceId {
        DeviceId::try_from(URL_SAFE_NO_PAD.encode([fill; DEVICE_BYTES])).unwrap()
    }

    fn key(fill: u8) -> FollowKey {
        FollowKey {
            device: device(fill),
            node: NODE.to_owned(),
            session: SessionId::generate(),
        }
    }

    fn wall() -> Timestamp {
        Timestamp::from_second(WALL_SECONDS).unwrap()
    }

    fn snapshot(state: PaneState, done: usize) -> Snapshot {
        let states: Vec<TodoState> = (0..TODOS)
            .map(|index| {
                if index < done {
                    TodoState::Completed
                } else {
                    TodoState::Pending
                }
            })
            .collect();
        Snapshot {
            state,
            todos: Some(TodoSummary::of(&states, |state| (STEP_TEXT, *state))),
            subagents: 0,
            shells: 0,
            request: None,
        }
    }

    fn working(done: usize) -> Observed {
        Observed::Seen(snapshot(PaneState::Working, done))
    }

    fn idle() -> Observed {
        Observed::Seen(snapshot(PaneState::Idle, 0))
    }

    /// Runs one pass where each session is seen as `seen` says.
    struct World {
        tracker: Tracker,
        seen: HashMap<SessionId, Observed>,
    }

    impl World {
        fn new() -> Self {
            Self {
                tracker: Tracker::default(),
                seen: HashMap::new(),
            }
        }

        fn follow(&mut self, key: &FollowKey, now: Instant) -> u64 {
            self.tracker.follow(key.clone(), now, wall()).unwrap()
        }

        fn see(&mut self, key: &FollowKey, observed: Observed) {
            self.seen.insert(key.session, observed);
        }

        fn step(&mut self, now: Instant) -> Step {
            let seen = &self.seen;
            self.tracker.step(
                &TIMING,
                now,
                wall(),
                |_| true,
                |_, session| seen.get(&session).cloned().unwrap_or(Observed::Unknown),
            )
        }

        fn sent(&mut self, now: Instant) -> Vec<Due> {
            self.step(now).due
        }
    }

    #[test]
    fn every_visible_change_is_urgent() {
        let mut world = World::new();
        let start = Instant::now();
        let followed = key(ONE_DEVICE);
        let generation = world.follow(&followed, start);
        world.see(&followed, working(0));

        let first = world.sent(start);
        world.see(&followed, working(1));
        let progress = world.sent(start + TIMING.spacing);

        assert_eq!(first.len(), 1);
        assert_eq!(first[0].urgency, Urgency::High);
        assert_eq!(first[0].generation, generation);
        assert_eq!(first[0].phase, Phase::Running);
        assert_eq!(first[0].rev, WALL_MILLIS);
        assert_eq!(
            first[0].expires,
            WALL_SECONDS + i64::try_from(TIMING.lease.as_secs()).unwrap()
        );
        assert_eq!(progress.len(), 1);
        assert_eq!(progress[0].urgency, Urgency::High);
        assert_eq!(progress[0].rev, WALL_MILLIS + 1);
        assert_eq!(progress[0].snapshot.todos.as_ref().unwrap().done, 1);
    }

    #[test]
    fn an_unchanged_snapshot_is_not_sent_again() {
        let mut world = World::new();
        let start = Instant::now();
        let followed = key(ONE_DEVICE);
        world.follow(&followed, start);
        world.see(&followed, working(0));
        world.sent(start);

        let step = world.step(start + TIMING.spacing);

        assert!(step.due.is_empty());
        assert_eq!(step.next, Some(start + TIMING.renew));
    }

    #[test]
    fn changes_within_the_spacing_coalesce_to_the_newest() {
        let mut world = World::new();
        let start = Instant::now();
        let followed = key(ONE_DEVICE);
        world.follow(&followed, start);
        world.see(&followed, working(0));
        world.sent(start);

        world.see(&followed, working(1));
        let held = world.step(start + TICK);
        world.see(&followed, working(2));
        let still_held = world.step(start + TICK * 2);
        let sent = world.sent(start + TIMING.spacing);

        assert!(held.due.is_empty());
        assert_eq!(held.next, Some(start + TIMING.spacing));
        assert!(still_held.due.is_empty());
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].snapshot.todos.as_ref().unwrap().done, 2);
    }

    #[test]
    fn spacing_is_per_device() {
        let mut world = World::new();
        let start = Instant::now();
        let mine = key(ONE_DEVICE);
        let theirs = key(OTHER_DEVICE);
        world.follow(&mine, start);
        world.follow(&theirs, start);
        world.see(&mine, working(0));
        world.see(&theirs, working(0));

        assert_eq!(world.sent(start).len(), 2);
    }

    #[test]
    fn draining_is_fair_and_ends_go_first() {
        let mut world = World::new();
        let start = Instant::now();
        let [first, second, third] = [key(ONE_DEVICE), key(ONE_DEVICE), key(ONE_DEVICE)];
        for followed in [&first, &second, &third] {
            world.follow(followed, start);
            world.see(followed, working(0));
        }
        let mut shown = Vec::new();
        for slot in 0..3 {
            let sent = world.sent(start + TIMING.spacing * slot);
            assert_eq!(sent.len(), 1);
            shown.push(sent[0].key.clone());
        }
        assert_eq!(shown, [first.clone(), second.clone(), third.clone()]);
        for followed in [&first, &second] {
            world.see(followed, working(1));
        }
        world.see(&third, idle());
        let resting = start + TIMING.spacing * 3;
        let oldest_first = world.sent(resting);

        let after_grace = resting + TIMING.end_grace;
        let ended = world.sent(after_grace);
        let next = world.sent(after_grace + TIMING.spacing);

        assert_eq!(oldest_first[0].key, first);
        assert_eq!(ended[0].key, third);
        assert_eq!(ended[0].phase, Phase::Ended);
        assert_eq!(ended[0].urgency, Urgency::High);
        assert_eq!(next[0].key, second);
    }

    #[test_case(true ; "queued_turn_starts_within_the_grace")]
    #[test_case(false ; "turn_over")]
    fn end_waits_out_the_grace(queued: bool) {
        let mut world = World::new();
        let start = Instant::now();
        let followed = key(ONE_DEVICE);
        world.follow(&followed, start);
        world.see(&followed, working(0));
        world.sent(start);

        let resting = start + TIMING.spacing;
        world.see(&followed, idle());
        let in_grace = world.step(resting);
        if queued {
            world.see(&followed, working(0));
        }
        let after_grace = world.sent(resting + TIMING.end_grace);

        assert!(in_grace.due.is_empty());
        assert_eq!(in_grace.next, Some(resting + TIMING.end_grace));
        let listed = world.tracker.followed(&followed.device);
        if queued {
            assert!(after_grace.is_empty());
            assert_eq!(listed.len(), 1);
        } else {
            assert_eq!(after_grace[0].phase, Phase::Ended);
            assert!(listed.is_empty());
        }
    }

    #[test]
    fn background_work_holds_the_end_until_it_finishes() {
        let mut world = World::new();
        let start = Instant::now();
        let followed = key(ONE_DEVICE);
        world.follow(&followed, start);
        world.see(&followed, working(0));
        world.sent(start);

        let resting = start + TIMING.spacing;
        world.see(
            &followed,
            Observed::Seen(Snapshot {
                subagents: 1,
                ..snapshot(PaneState::Idle, 0)
            }),
        );
        let still_running = world.sent(resting);
        let past_grace = world.sent(resting + TIMING.spacing + TIMING.end_grace);
        let finished_at = resting + TIMING.spacing * 3;
        world.see(&followed, idle());
        world.step(finished_at);
        let ended = world.sent(finished_at + TIMING.end_grace);

        assert_eq!(still_running[0].phase, Phase::Running);
        assert_eq!(still_running[0].snapshot.subagents, 1);
        assert!(past_grace.is_empty());
        assert_eq!(ended[0].phase, Phase::Ended);
    }

    #[test]
    fn a_closed_session_ends_its_turn() {
        let mut world = World::new();
        let start = Instant::now();
        let followed = key(ONE_DEVICE);
        world.follow(&followed, start);
        world.see(&followed, working(0));
        world.sent(start);

        world.see(&followed, Observed::Closed);
        world.step(start + TIMING.spacing);
        let ended = world.sent(start + TIMING.spacing + TIMING.end_grace);

        assert_eq!(ended[0].phase, Phase::Ended);
    }

    #[test_case(idle() ; "idle_after_working")]
    #[test_case(Observed::Closed ; "closed_after_working")]
    fn follower_receives_turn_end_for_one_grace_after_card_ends(last: Observed) {
        let mut world = World::new();
        let key = key(ONE_DEVICE);
        let start = Instant::now();
        world.follow(&key, start);
        world.see(&key, working(0));
        world.sent(start);
        assert!(world.tracker.receives_end(&key, start));
        world.see(&key, last);
        world.step(start + TIMING.spacing);
        let end = start + TIMING.spacing + TIMING.end_grace;
        assert_eq!(world.sent(end)[0].phase, Phase::Ended);
        assert!(world.tracker.receives_end(&key, end));
        assert!(!world.tracker.receives_end(&key, end + TIMING.end_grace));
    }

    #[test_case(idle() ; "idle_before_the_prompt")]
    #[test_case(Observed::Closed ; "closed")]
    #[test_case(Observed::Unknown ; "out_of_sight")]
    fn a_turn_that_never_starts_ends_without_a_push(observed: Observed) {
        let mut world = World::new();
        let start = Instant::now();
        let followed = key(ONE_DEVICE);
        world.follow(&followed, start);
        world.see(&followed, observed);

        let waiting = world.step(start + TIMING.end_grace);
        let listed = world.tracker.followed(&followed.device).len();
        let lapsed = world.step(start + TIMING.start_window);

        assert!(waiting.due.is_empty());
        assert_eq!(waiting.next, Some(start + TIMING.start_window));
        assert_eq!(listed, 1);
        assert!(lapsed.due.is_empty());
        assert!(world.tracker.followed(&followed.device).is_empty());
    }

    #[test]
    fn a_turn_too_short_to_show_ends_without_a_push() {
        let mut world = World::new();
        let start = Instant::now();
        let shown = key(ONE_DEVICE);
        let quick = key(ONE_DEVICE);
        world.follow(&shown, start);
        world.see(&shown, working(0));
        world.sent(start);
        world.follow(&quick, start);
        world.see(&quick, working(0));
        world.step(start + TICK);

        world.see(&quick, idle());
        world.step(start + TICK * 2);
        let after_grace = world.sent(start + TICK * 2 + TIMING.end_grace);

        assert!(after_grace.is_empty());
        assert_eq!(world.tracker.followed(&quick.device).len(), 1);
    }

    #[test]
    fn a_quiet_turn_renews_its_lease() {
        let mut world = World::new();
        let start = Instant::now();
        let followed = key(ONE_DEVICE);
        world.follow(&followed, start);
        world.see(&followed, working(0));
        let first = world.sent(start);

        let renewed = world.sent(start + TIMING.renew);

        assert_eq!(renewed.len(), 1);
        assert_eq!(renewed[0].snapshot, first[0].snapshot);
        assert_eq!(renewed[0].urgency, Urgency::Normal);
        assert!(renewed[0].rev > first[0].rev);
        assert_eq!(renewed[0].until, start + TIMING.renew + TIMING.lease);
    }

    #[test]
    fn an_offline_node_leaves_the_card_to_run_out() {
        let mut world = World::new();
        let start = Instant::now();
        let followed = key(ONE_DEVICE);
        world.follow(&followed, start);
        world.see(&followed, working(0));
        world.sent(start);

        world.see(&followed, Observed::Unknown);
        let offline = world.step(start + TIMING.renew);
        let listed = world.tracker.followed(&followed.device).len();
        let lapsed = world.step(start + TIMING.lease);

        assert!(offline.due.is_empty());
        assert_eq!(offline.next, Some(start + TIMING.lease));
        assert_eq!(listed, 1);
        assert!(lapsed.due.is_empty());
        assert!(world.tracker.followed(&followed.device).is_empty());
    }

    #[test]
    fn a_stale_end_is_older_than_the_next_turn() {
        let mut world = World::new();
        let start = Instant::now();
        let followed = key(ONE_DEVICE);
        let first_turn = world.follow(&followed, start);
        world.see(&followed, working(0));
        world.sent(start);
        world.see(&followed, idle());
        world.step(start + TIMING.spacing);
        let ended = world.sent(start + TIMING.spacing + TIMING.end_grace);

        let next_start = start + TIMING.spacing * 3;
        let second_turn = world.follow(&followed, next_start);
        world.see(&followed, working(0));
        let started = world.sent(next_start);

        assert_eq!(ended[0].generation, first_turn);
        assert_eq!(started[0].generation, second_turn);
        assert!(second_turn > first_turn);
        assert!(started[0].rev > ended[0].rev);
        assert_eq!(started[0].urgency, Urgency::High);
    }

    #[test]
    fn a_device_without_live_pushes_gets_none() {
        let mut tracker = Tracker::default();
        let start = Instant::now();
        let followed = key(ONE_DEVICE);
        tracker.follow(followed.clone(), start, wall()).unwrap();

        let step = tracker.step(&TIMING, start, wall(), |_| false, |_, _| working(0));

        assert!(step.due.is_empty());
    }

    #[test]
    fn a_device_holds_a_bounded_number_of_follows() {
        let mut tracker = Tracker::default();
        let start = Instant::now();
        let held: Vec<FollowKey> = (0..MAX_FOLLOWS).map(|_| key(ONE_DEVICE)).collect();
        for followed in &held {
            tracker.follow(followed.clone(), start, wall()).unwrap();
        }

        assert!(tracker.follow(key(ONE_DEVICE), start, wall()).is_err());
        assert!(tracker.follow(held[0].clone(), start, wall()).is_ok());
        assert!(tracker.follow(key(OTHER_DEVICE), start, wall()).is_ok());
    }

    #[test_case(None, Unfollowed::Removed ; "unconditional")]
    #[test_case(Some(true), Unfollowed::Removed ; "same_generation")]
    #[test_case(Some(false), Unfollowed::Newer ; "older_generation")]
    fn unfollow_is_conditional(same: Option<bool>, expected: Unfollowed) {
        let mut tracker = Tracker::default();
        let start = Instant::now();
        let followed = key(ONE_DEVICE);
        let older = tracker.follow(followed.clone(), start, wall()).unwrap();
        let newer = tracker.follow(followed.clone(), start, wall()).unwrap();

        let generation = same.map(|same| if same { newer } else { older });

        assert_eq!(tracker.unfollow(&followed, generation), expected);
        assert_eq!(
            tracker.followed(&followed.device).len(),
            usize::from(expected == Unfollowed::Newer)
        );
        assert_eq!(tracker.unfollow(&key(ONE_DEVICE), None), Unfollowed::Absent);
    }

    #[test]
    fn signed_out_devices_lose_their_follows() {
        let mut tracker = Tracker::default();
        let start = Instant::now();
        let mine = key(ONE_DEVICE);
        let theirs = key(OTHER_DEVICE);
        tracker.follow(mine.clone(), start, wall()).unwrap();
        tracker.follow(theirs.clone(), start, wall()).unwrap();

        tracker.retain_devices(|device| *device == mine.device);

        assert_eq!(tracker.followed(&mine.device).len(), 1);
        assert!(tracker.followed(&theirs.device).is_empty());
    }

    #[test_case(PaneState::Blocked(Some(BlockKind::Permission)) ; "blocked")]
    #[test_case(PaneState::Working ; "working")]
    fn a_wait_on_the_user_is_part_of_the_turn(state: PaneState) {
        let mut world = World::new();
        let start = Instant::now();
        let followed = key(ONE_DEVICE);
        world.follow(&followed, start);
        world.see(&followed, Observed::Seen(snapshot(state, 0)));

        let sent = world.sent(start);

        assert_eq!(sent[0].snapshot.state, state);
    }
}
