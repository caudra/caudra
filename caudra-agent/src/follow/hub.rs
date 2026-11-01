//! The server's side of following: which terminal holds each session, and
//! the one follower each followed session hands its events to.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::mem;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use caudra_storage::id::CaudraId;
use flume::{Receiver, Sender, TrySendError};

use super::{Epoch, StreamEvent, TOO_MANY_TERMINALS};

/// Far more than the terminals one person keeps open.
pub const MAX_TERMINALS: usize = 32;
pub const MAX_FOLLOWED_SESSIONS: usize = 64;
/// What a follower may fall behind by before its session's events drop,
/// each drop a gap storage fills in.
const FOLLOWER_QUEUE: usize = 1024;
const TOO_MANY_FOLLOWED: &str = "too many sessions are followed on this server";

#[derive(Debug, Clone, PartialEq)]
pub enum FollowEvent {
    /// A terminal says it holds the session.
    Held,
    /// What the terminal streamed, with the epoch it was observed in.
    Stream(Epoch, StreamEvent),
    /// The terminal that held the session let go of it or hung up.
    Released,
    /// The terminal that held the session lost it: its lease was found not
    /// held by its process, or another terminal took the session. What it
    /// streamed gives way to what storage holds. Only a wake: the follower
    /// learns of it from [`Subscription::take_revoked`], which no full queue
    /// can lose.
    Revoked,
}

/// An event as its follower's queue holds it: with how many times the
/// session was revoked when it was told, so one told before a revocation
/// is known stale however late it is taken.
#[derive(Debug, Clone, PartialEq)]
pub struct Told {
    revocations: u64,
    pub event: FollowEvent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum HubRefusal {
    #[error("{TOO_MANY_TERMINALS}")]
    TooManyTerminals,
    #[error("{TOO_MANY_FOLLOWED}")]
    TooManyFollowed,
}

#[derive(Default)]
pub struct FollowHub {
    state: Mutex<HubState>,
}

#[derive(Default)]
struct HubState {
    next_terminal: u64,
    terminals: HashMap<u64, Terminal>,
    sessions: HashMap<CaudraId, SessionEntry>,
}

struct Terminal {
    pid: u32,
    changed: Sender<()>,
    /// The sessions it says it holds: each held by it, or set aside while
    /// its lease could not be read or another terminal took it, until a
    /// recheck finds its lease its process's and nobody holding it.
    claims: HashSet<CaudraId>,
}

#[derive(Default)]
struct SessionEntry {
    holder: Option<u64>,
    incarnation: Option<(u32, u64)>,
    begun: bool,
    /// The process that held it last, whose streaming a hand-off to
    /// another drops even when it let go first.
    last: Option<u32>,
    follower: Option<Follower>,
}

struct Follower {
    events: Sender<Told>,
    /// The follower's own queue, which a revocation empties of what went
    /// stale.
    queued: Receiver<Told>,
    gap: Arc<AtomicBool>,
    revocations: Arc<AtomicU64>,
    ownership_revision: Arc<AtomicU64>,
}

impl Follower {
    fn tell(&self, event: FollowEvent) {
        if matches!(event, FollowEvent::Held | FollowEvent::Released) {
            self.ownership_revision.fetch_add(1, Ordering::AcqRel);
        }
        let told = Told {
            revocations: self.revocations.load(Ordering::Acquire),
            event,
        };
        if let Err(TrySendError::Full(_)) = self.events.try_send(told) {
            self.gap.store(true, Ordering::Release);
        }
    }

    /// Makes everything told so far stale and drops it, so a follower that
    /// fell behind has room for what the next holder streams, then wakes it.
    fn revoke(&self) {
        self.ownership_revision.fetch_add(1, Ordering::AcqRel);
        let revocations = self.revocations.fetch_add(1, Ordering::AcqRel) + 1;
        self.queued.drain().for_each(drop);
        let _ = self.events.try_send(Told {
            revocations,
            event: FollowEvent::Revoked,
        });
    }
}

impl HubState {
    fn changed(&self, holder: Option<u64>) {
        if let Some(terminal) = holder.and_then(|holder| self.terminals.get(&holder)) {
            let _ = terminal.changed.try_send(());
        }
    }

    /// Leaves `session` held by none, which its follower hears as `told`.
    fn release(&mut self, session: CaudraId, told: FollowEvent) {
        if let Entry::Occupied(mut entry) = self.sessions.entry(session) {
            entry.get_mut().holder = None;
            entry.get_mut().begun = false;
            match (&entry.get().follower, told) {
                (Some(follower), FollowEvent::Revoked) => follower.revoke(),
                (Some(follower), told) => follower.tell(told),
                (None, _) => {
                    entry.remove();
                }
            }
        }
    }

    /// Has `terminal` hold `session`, and says whether it did not already.
    /// The terminal that held it before loses it first, and its follower
    /// drops what that one streamed, as it does when the one that held it
    /// last let go of it, so a session is only ever one terminal's. The one
    /// before keeps its claim, set aside, so whichever process its lease
    /// reads as on a recheck ends up holding it.
    fn take(&mut self, session: CaudraId, terminal: u64) -> bool {
        let Some(pid) = self.terminals.get(&terminal).map(|terminal| terminal.pid) else {
            return false;
        };
        let (holder, last) = self
            .sessions
            .get(&session)
            .map_or((None, None), |entry| (entry.holder, entry.last));
        if holder == Some(terminal) {
            return false;
        }
        if holder.is_some() {
            self.changed(holder);
        }
        let entry = self.sessions.entry(session).or_default();
        if last.is_some_and(|last| last != pid)
            && let Some(follower) = &entry.follower
        {
            follower.revoke();
        }
        entry.holder = Some(terminal);
        entry.begun = false;
        entry.last = Some(pid);
        if let Some(follower) = &entry.follower {
            follower.tell(FollowEvent::Held);
        }
        true
    }

    /// Whether some terminal holds `session`.
    fn held(&self, session: &CaudraId) -> bool {
        self.sessions
            .get(session)
            .is_some_and(|entry| entry.holder.is_some())
    }

    /// Whether `terminal` holds `session`.
    fn holds(&self, session: &CaudraId, terminal: u64) -> bool {
        self.sessions.get(session).and_then(|entry| entry.holder) == Some(terminal)
    }

    /// What `terminal` claims, empty once it is gone.
    fn claims(&mut self, terminal: u64) -> Option<&mut HashSet<CaudraId>> {
        self.terminals
            .get_mut(&terminal)
            .map(|terminal| &mut terminal.claims)
    }
}

impl FollowHub {
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    /// A terminal that connected, holding nothing yet.
    pub fn attach(self: &Arc<Self>, pid: u32) -> Result<TerminalLink, HubRefusal> {
        let mut state = self.state();
        if state.terminals.len() >= MAX_TERMINALS {
            return Err(HubRefusal::TooManyTerminals);
        }
        let id = state.next_terminal;
        state.next_terminal += 1;
        let (changed, changes) = flume::bounded(1);
        state.terminals.insert(
            id,
            Terminal {
                pid,
                changed,
                claims: HashSet::new(),
            },
        );
        Ok(TerminalLink {
            hub: Arc::clone(self),
            id,
            pid,
            changes,
        })
    }

    /// Hands every event of `session` to the subscription returned, until it
    /// is dropped. A later one for the same session takes its place.
    pub fn follow(self: &Arc<Self>, session: CaudraId) -> Result<Subscription, HubRefusal> {
        let mut state = self.state();
        let followed = state
            .sessions
            .values()
            .filter(|entry| entry.follower.is_some())
            .count();
        let following = state
            .sessions
            .get(&session)
            .is_some_and(|entry| entry.follower.is_some());
        if !following && followed >= MAX_FOLLOWED_SESSIONS {
            return Err(HubRefusal::TooManyFollowed);
        }
        let entry = state.sessions.entry(session).or_default();
        let (events, received) = flume::bounded(FOLLOWER_QUEUE);
        let gap = Arc::new(AtomicBool::new(false));
        let revocations = Arc::new(AtomicU64::new(0));
        let ownership_revision = Arc::new(AtomicU64::new(0));
        entry.follower = Some(Follower {
            events,
            queued: received.clone(),
            gap: Arc::clone(&gap),
            revocations: Arc::clone(&revocations),
            ownership_revision: Arc::clone(&ownership_revision),
        });
        let holder = entry.holder;
        state.changed(holder);
        Ok(Subscription {
            hub: Arc::clone(self),
            session,
            events: received,
            gap,
            revocations,
            ownership_revision,
            handled: AtomicU64::new(0),
        })
    }

    fn state(&self) -> MutexGuard<'_, HubState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One terminal's follow connection. Dropping it lets go of every session it
/// held, which each follower hears.
pub struct TerminalLink {
    hub: Arc<FollowHub>,
    id: u64,
    pid: u32,
    changes: Receiver<()>,
}

impl TerminalLink {
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Claims exactly `held` and `aside` from now on: holds each of `held`,
    /// taking it from any terminal that held it, and sets aside each of
    /// `aside`, whose lease could not be read, for [`Self::restore`].
    pub fn hold(&self, held: &[CaudraId], aside: &[CaudraId]) {
        let mut state = self.hub.state();
        let claims = held.iter().chain(aside).copied().collect();
        let Some(before) = state
            .claims(self.id)
            .map(|claims_before| mem::replace(claims_before, claims))
        else {
            return;
        };
        for gone in before
            .iter()
            .filter(|id| !held.contains(id) && !aside.contains(id))
        {
            if state.holds(gone, self.id) {
                state.release(*gone, FollowEvent::Released);
            }
        }
        for session in aside {
            if state.holds(session, self.id) {
                state.release(*session, FollowEvent::Revoked);
            }
        }
        for &session in held {
            state.take(session, self.id);
        }
    }

    /// Gives up `sessions`, whose lease another process was found to hold:
    /// each one's follower drops what this terminal streamed, and none of its
    /// later events reaches one until a hold finds the lease held again.
    pub fn revoke(&self, sessions: &[CaudraId]) {
        self.lose(sessions, true);
    }

    /// Sets `sessions` aside, whose lease could not be read as this
    /// terminal's process's: each one's follower drops what this terminal
    /// streamed, but the claim stays for [`Self::restore`] once the lease
    /// reads as held again.
    pub fn suspend(&self, sessions: &[CaudraId]) {
        self.lose(sessions, false);
    }

    fn lose(&self, sessions: &[CaudraId], unclaim: bool) {
        let mut state = self.hub.state();
        let mut lost = false;
        for session in sessions {
            if unclaim && let Some(claims) = state.claims(self.id) {
                claims.remove(session);
            }
            if state.holds(session, self.id) {
                state.release(*session, FollowEvent::Revoked);
                lost = true;
            }
        }
        if lost {
            state.changed(Some(self.id));
        }
    }

    /// Holds again those of `sessions` this terminal still claims and no
    /// terminal holds, whose lease reads as its process's again.
    pub fn restore(&self, sessions: &[CaudraId]) {
        let mut state = self.hub.state();
        let mut restored = false;
        for &session in sessions {
            if !state.held(&session)
                && state
                    .claims(self.id)
                    .is_some_and(|claims| claims.contains(&session))
            {
                restored |= state.take(session, self.id);
            }
        }
        if restored {
            state.changed(Some(self.id));
        }
    }

    /// The sessions this terminal holds that a browser follows.
    pub fn followed(&self) -> Vec<CaudraId> {
        let state = self.hub.state();
        state
            .sessions
            .iter()
            .filter(|(_, entry)| entry.holder == Some(self.id) && entry.follower.is_some())
            .map(|(&id, _)| id)
            .collect()
    }

    /// The claims whose lease is worth reading again: those a browser
    /// follows, and those set aside.
    pub fn rechecked(&self) -> Vec<CaudraId> {
        let state = self.hub.state();
        let Some(terminal) = state.terminals.get(&self.id) else {
            return Vec::new();
        };
        terminal
            .claims
            .iter()
            .filter(|session| {
                state
                    .sessions
                    .get(session)
                    .is_none_or(|entry| entry.holder != Some(self.id) || entry.follower.is_some())
            })
            .copied()
            .collect()
    }

    /// Hands `event` to the follower of `session`, if this terminal holds it
    /// and one follows it; one that fell behind misses it, as a gap.
    pub fn publish(&self, session: CaudraId, incarnation: u64, epoch: Epoch, event: StreamEvent) {
        let state = self.hub.state();
        if let Some(entry) = state.sessions.get(&session)
            && entry.holder == Some(self.id)
            && entry.begun
            && entry.incarnation == Some((self.pid, incarnation))
            && let Some(follower) = &entry.follower
        {
            follower.tell(FollowEvent::Stream(epoch, event));
        }
    }

    /// Establishes the current load only on a lease-validated holder link.
    /// A reconnect of that load preserves queued events; a replacement
    /// invalidates them even when its generation equals the previous one's.
    pub fn begin(&self, session: CaudraId, incarnation: u64) {
        let mut state = self.hub.state();
        if let Some(entry) = state.sessions.get_mut(&session)
            && entry.holder == Some(self.id)
        {
            if entry
                .incarnation
                .is_some_and(|(pid, load)| pid == self.pid && load > incarnation)
            {
                return;
            }
            let replaced = entry.incarnation != Some((self.pid, incarnation));
            if !replaced && entry.begun {
                return;
            }
            if replaced
                && entry.incarnation.is_some()
                && let Some(follower) = &entry.follower
            {
                follower.revoke();
            }
            entry.incarnation = Some((self.pid, incarnation));
            entry.begun = true;
            if let Some(follower) = &entry.follower {
                follower.tell(FollowEvent::Held);
            }
        }
    }

    /// Wakes once the sessions a browser follows may have changed.
    pub fn changes(&self) -> &Receiver<()> {
        &self.changes
    }
}

impl Drop for TerminalLink {
    fn drop(&mut self) {
        let mut state = self.hub.state();
        state.terminals.remove(&self.id);
        let held: Vec<_> = state
            .sessions
            .iter()
            .filter(|(_, entry)| entry.holder == Some(self.id))
            .map(|(&id, _)| id)
            .collect();
        for session in held {
            state.release(session, FollowEvent::Released);
        }
    }
}

/// The follower of one session. A follower that fell behind finds a gap, and
/// one whose terminal lost the session finds it revoked.
pub struct Subscription {
    hub: Arc<FollowHub>,
    session: CaudraId,
    events: Receiver<Told>,
    gap: Arc<AtomicBool>,
    revocations: Arc<AtomicU64>,
    ownership_revision: Arc<AtomicU64>,
    /// The revocations [`Self::take_revoked`] already answered for.
    handled: AtomicU64,
}

impl Subscription {
    /// Changes independently of the bounded event queue, including a held/revoked cycle.
    pub fn ownership_revision(&self) -> u64 {
        self.ownership_revision.load(Ordering::Acquire)
    }

    /// Fences lease reads started before the follower reconciled its ownership.
    pub fn ownership_changed(&self) {
        self.ownership_revision.fetch_add(1, Ordering::AcqRel);
    }

    /// The load established by the currently validated holder, if any.
    pub fn incarnation(&self) -> Option<(u32, u64)> {
        let state = self.hub.state();
        let entry = state.sessions.get(&self.session)?;
        if !entry.begun {
            return None;
        }
        let holder = state.terminals.get(&entry.holder?)?;
        entry.incarnation.filter(|(pid, _)| *pid == holder.pid)
    }

    pub fn events(&self) -> &Receiver<Told> {
        &self.events
    }

    /// What `told` says, unless the session was revoked since it was told,
    /// which leaves it stale.
    pub fn current(&self, told: Told) -> Option<FollowEvent> {
        self.is_current(&told).then_some(told.event)
    }

    /// Checks before a storage read without consuming the event, so its
    /// revocation can be checked again after the read completes.
    pub fn is_current(&self, told: &Told) -> bool {
        told.revocations == self.revocations.load(Ordering::Acquire)
    }

    /// Whether the session was revoked since it last asked, which it asks
    /// before the gap: a revocation says more than events dropped.
    pub fn take_revoked(&self) -> bool {
        let revocations = self.revocations.load(Ordering::Acquire);
        self.handled.swap(revocations, Ordering::AcqRel) != revocations
    }

    /// Whether events were dropped since it last asked.
    pub fn take_gap(&self) -> bool {
        self.gap.swap(false, Ordering::AcqRel)
    }

    /// Whether a connected terminal says it holds the session.
    pub fn held(&self) -> bool {
        self.hub
            .state()
            .sessions
            .get(&self.session)
            .is_some_and(|entry| entry.holder.is_some())
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        let mut state = self.hub.state();
        let Entry::Occupied(mut entry) = state.sessions.entry(self.session) else {
            return;
        };
        if !entry
            .get()
            .follower
            .as_ref()
            .is_some_and(|follower| Arc::ptr_eq(&follower.gap, &self.gap))
        {
            return;
        }
        entry.get_mut().follower = None;
        let holder = entry.get().holder;
        if holder.is_none() {
            entry.remove();
        }
        state.changed(holder);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PID: u32 = 4242;
    const REFUSED_FOLLOWS: usize = 100;

    fn text(message: CaudraId) -> StreamEvent {
        StreamEvent::Text {
            message,
            text: "x".into(),
        }
    }

    #[test]
    fn a_held_session_streams_to_its_follower() {
        let hub = FollowHub::new();
        let session = CaudraId::generate();
        let terminal = hub.attach(PID).unwrap();
        terminal.hold(&[session], &[]);
        terminal.begin(session, 0);
        let follower = hub.follow(session).unwrap();

        terminal.publish(session, 0, Epoch::default(), text(session));

        assert_eq!(
            follower.events().try_recv().map(|told| told.event),
            Ok(FollowEvent::Stream(Epoch::default(), text(session)))
        );
        assert_eq!(terminal.followed(), [session]);
    }

    #[test]
    fn a_session_another_terminal_holds_streams_nothing() {
        let hub = FollowHub::new();
        let session = CaudraId::generate();
        let holder = hub.attach(PID).unwrap();
        let other = hub.attach(PID + 1).unwrap();
        holder.hold(&[session], &[]);
        holder.begin(session, 0);
        let follower = hub.follow(session).unwrap();

        other.publish(session, 0, Epoch::default(), text(session));

        assert!(follower.events().is_empty());
        assert!(other.followed().is_empty());
    }

    #[test]
    fn a_hang_up_releases_what_the_terminal_held() {
        let hub = FollowHub::new();
        let session = CaudraId::generate();
        let terminal = hub.attach(PID).unwrap();
        terminal.hold(&[session], &[]);
        terminal.begin(session, 0);
        let follower = hub.follow(session).unwrap();

        drop(terminal);

        assert_eq!(
            follower.events().try_recv().map(|told| told.event),
            Ok(FollowEvent::Released)
        );
        assert!(!follower.held());
    }

    #[test]
    fn a_follower_that_falls_behind_finds_a_gap() {
        let hub = FollowHub::new();
        let session = CaudraId::generate();
        let terminal = hub.attach(PID).unwrap();
        terminal.hold(&[session], &[]);
        terminal.begin(session, 0);
        let follower = hub.follow(session).unwrap();

        for _ in 0..=FOLLOWER_QUEUE {
            terminal.publish(session, 0, Epoch::default(), text(session));
        }

        assert!(follower.take_gap());
        assert!(!follower.take_gap());
    }

    #[test]
    fn a_follow_wakes_the_holding_terminal() {
        let hub = FollowHub::new();
        let session = CaudraId::generate();
        let terminal = hub.attach(PID).unwrap();
        terminal.hold(&[session], &[]);
        terminal.begin(session, 0);

        let follower = hub.follow(session).unwrap();
        assert_eq!(terminal.changes().try_recv(), Ok(()));
        drop(follower);

        assert_eq!(terminal.changes().try_recv(), Ok(()));
        assert!(terminal.followed().is_empty());
    }

    #[test]
    fn terminals_past_the_limit_are_refused() {
        let hub = FollowHub::new();
        let _attached: Vec<_> = (0..MAX_TERMINALS)
            .map(|_| hub.attach(PID).unwrap())
            .collect();

        assert_eq!(hub.attach(PID).err(), Some(HubRefusal::TooManyTerminals));
    }

    /// R2-W4: a refused follow leaves nothing behind.
    #[test]
    fn refused_follows_leave_the_hub_as_it_was() {
        let hub = FollowHub::new();
        let _followed: Vec<_> = (0..MAX_FOLLOWED_SESSIONS)
            .map(|_| hub.follow(CaudraId::generate()).unwrap())
            .collect();
        let sessions = hub.state().sessions.len();

        for _ in 0..REFUSED_FOLLOWS {
            assert_eq!(
                hub.follow(CaudraId::generate()).err(),
                Some(HubRefusal::TooManyFollowed)
            );
        }

        assert_eq!(hub.state().sessions.len(), sessions);
    }

    /// What `follower` takes now that is current, in order.
    fn current(follower: &Subscription) -> Vec<FollowEvent> {
        follower
            .events()
            .drain()
            .filter_map(|told| follower.current(told))
            .collect()
    }

    /// R5-Y1a: a terminal revoked while its follower's queue is full is
    /// still found revoked, and nothing it told before is current.
    #[test]
    fn a_revocation_over_a_full_queue_is_kept_and_what_was_told_goes_stale() {
        let hub = FollowHub::new();
        let session = CaudraId::generate();
        let terminal = hub.attach(PID).unwrap();
        terminal.hold(&[session], &[]);
        terminal.begin(session, 0);
        let follower = hub.follow(session).unwrap();
        for _ in 0..=FOLLOWER_QUEUE {
            terminal.publish(session, 0, Epoch::default(), text(session));
        }

        terminal.revoke(&[session]);

        assert!(follower.take_revoked());
        assert!(!follower.take_revoked());
        assert_eq!(current(&follower), [FollowEvent::Revoked]);
    }

    /// A revocation over a full queue leaves room for what the next holder
    /// streams, which a follower that fell behind would otherwise miss.
    #[test]
    fn the_next_holder_streams_past_a_revocation_over_a_full_queue() {
        let hub = FollowHub::new();
        let session = CaudraId::generate();
        let revoked = hub.attach(PID).unwrap();
        revoked.hold(&[session], &[]);
        revoked.begin(session, 0);
        let follower = hub.follow(session).unwrap();
        for _ in 0..=FOLLOWER_QUEUE {
            revoked.publish(session, 0, Epoch::default(), text(session));
        }
        revoked.revoke(&[session]);
        let next = hub.attach(PID + 1).unwrap();

        next.hold(&[session], &[]);
        next.begin(session, 0);
        next.publish(session, 0, Epoch::default(), text(session));

        assert_eq!(
            current(&follower),
            [
                FollowEvent::Revoked,
                FollowEvent::Held,
                FollowEvent::Stream(Epoch::default(), text(session))
            ]
        );
    }

    #[test_case::test_case(false; "available_queue")]
    #[test_case::test_case(true; "full_queue")]
    fn a_replacement_load_revokes_queued_events_and_rejects_old_controls(full: bool) {
        const OLD: u64 = 1;
        const NEW: u64 = 2;
        let hub = FollowHub::new();
        let session = CaudraId::generate();
        let terminal = hub.attach(PID).unwrap();
        terminal.hold(&[session], &[]);
        terminal.begin(session, OLD);
        let follower = hub.follow(session).unwrap();
        for _ in 0..if full { FOLLOWER_QUEUE } else { 1 } {
            terminal.publish(session, OLD, Epoch::default(), text(session));
        }
        terminal.begin(session, NEW);
        assert!(follower.take_revoked());
        assert!(
            current(&follower)
                .iter()
                .all(|event| !matches!(event, FollowEvent::Stream(..)))
        );
        terminal.begin(session, OLD);
        for event in [
            text(session),
            StreamEvent::Saved { items: 1 },
            StreamEvent::Gap,
        ] {
            terminal.publish(session, OLD, Epoch::default(), event);
        }
        assert!(current(&follower).is_empty());
        terminal.publish(session, NEW, Epoch::default(), text(session));
        assert_eq!(
            current(&follower),
            [FollowEvent::Stream(Epoch::default(), text(session))]
        );
    }

    #[test]
    fn reconnecting_the_same_load_preserves_events_but_requires_a_begin() {
        const LOAD: u64 = 1;
        let hub = FollowHub::new();
        let session = CaudraId::generate();
        let terminal = hub.attach(PID).unwrap();
        terminal.hold(&[session], &[]);
        terminal.begin(session, LOAD);
        let follower = hub.follow(session).unwrap();
        terminal.publish(session, LOAD, Epoch::default(), text(session));
        let queued = follower.events().try_recv().unwrap();
        drop(terminal);
        let terminal = hub.attach(PID).unwrap();
        terminal.hold(&[session], &[]);
        current(&follower);
        terminal.publish(session, LOAD, Epoch::default(), StreamEvent::Gap);
        assert!(current(&follower).is_empty());
        terminal.begin(session, LOAD);
        assert!(!follower.take_revoked());
        assert!(follower.current(queued).is_some());
        assert_eq!(follower.incarnation(), Some((PID, LOAD)));
    }

    /// R5-Y1b: a terminal that holds a session another holds takes it: the
    /// other's follower finds it revoked, and the other streams no more.
    #[test]
    fn a_terminal_taking_a_session_revokes_the_one_that_held_it() {
        let hub = FollowHub::new();
        let session = CaudraId::generate();
        let first = hub.attach(PID).unwrap();
        let second = hub.attach(PID + 1).unwrap();
        first.hold(&[session], &[]);
        first.begin(session, 0);
        let follower = hub.follow(session).unwrap();
        first.publish(session, 0, Epoch::default(), text(session));
        while first.changes().try_recv().is_ok() {}
        let taken = CaudraId::generate();

        second.hold(&[session], &[]);
        assert!(follower.take_revoked());

        second.begin(session, 0);
        first.publish(session, 0, Epoch::default(), text(session));
        second.publish(session, 0, Epoch::default(), text(taken));

        assert!(follower.take_revoked());
        assert_eq!(
            current(&follower),
            [
                FollowEvent::Revoked,
                FollowEvent::Held,
                FollowEvent::Stream(Epoch::default(), text(taken))
            ]
        );
        assert!(first.followed().is_empty());
        assert_eq!(first.rechecked(), [session]);
        assert_eq!(first.changes().try_recv(), Ok(()));
    }

    /// R5-Y4: a session set aside while its lease cannot be read stays
    /// claimed and is held again once restored; one revoked is not.
    #[test]
    fn a_suspended_session_is_restored_and_a_revoked_one_is_not() {
        let hub = FollowHub::new();
        let (suspended, revoked) = (CaudraId::generate(), CaudraId::generate());
        let terminal = hub.attach(PID).unwrap();
        terminal.hold(&[suspended, revoked], &[]);
        let followers = [suspended, revoked].map(|session| hub.follow(session).unwrap());

        terminal.suspend(&[suspended]);
        terminal.revoke(&[revoked]);
        assert!(terminal.followed().is_empty());
        assert_eq!(terminal.rechecked(), [suspended]);
        terminal.restore(&[suspended, revoked]);

        assert_eq!(terminal.followed(), [suspended]);
        assert_eq!(
            followers.map(|follower| (follower.take_revoked(), current(&follower))),
            [
                (true, vec![FollowEvent::Revoked, FollowEvent::Held]),
                (true, vec![FollowEvent::Revoked]),
            ]
        );
    }

    /// R6-Z4: a claim set aside is restored only once nobody holds the
    /// session, so a recheck never takes it from the terminal holding it;
    /// that one's own recheck lets go first should the lease be another's.
    #[test]
    fn a_claim_set_aside_is_not_restored_over_the_terminal_holding_it() {
        let hub = FollowHub::new();
        let session = CaudraId::generate();
        let follower = hub.follow(session).unwrap();
        let holder = hub.attach(PID).unwrap();
        let aside = hub.attach(PID).unwrap();
        holder.hold(&[session], &[]);
        holder.begin(session, 0);
        aside.hold(&[], &[session]);

        aside.restore(&[session]);

        assert_eq!(holder.followed(), [session]);
        assert!(aside.followed().is_empty());
        assert!(!follower.take_revoked());
    }
}
