//! Who drives each desktop: the agent, the user who took over in the viewer, or no one. Every
//! takeover and hand-back moves the desktop's generation on, which refuses the agent input
//! approved, queued or aimed at a screenshot before it.

use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasher, RandomState};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use caudra_storage::id::ComputerId;
use serde::Serialize;
use thiserror::Error;
use tokio::sync::watch;
use tokio::time::timeout;

use super::input::{Input, Pressed};
use super::lock;

/// How many ended holds a desktop remembers, for a session that asks how its hold ended.
const ENDED_KEPT: usize = 16;
/// How long the user's input waits for the agent's clipboard writes that started before the
/// takeover to end, before they are killed.
pub const WRITE_GRACE: Duration = Duration::from_secs(2);
/// How long the user's input then waits for those writes to be killed.
const CUT_WAIT: Duration = Duration::from_secs(10);
/// Keeps the first generation below 2^52, so it and the generations after it stay exact as
/// JavaScript numbers.
const GENERATION_SHIFT: u32 = 12;

/// Where every desktop's generations start in this process, random so a ticket an earlier
/// server gave never matches a generation of this one.
static FIRST_GENERATION: LazyLock<u64> =
    LazyLock::new(|| RandomState::new().hash_one(()) >> GENERATION_SHIFT);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Owner {
    #[default]
    Unclaimed,
    User,
    Agent,
}

/// The user holds the desktop for a session that waits until they hand it back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hold {
    pub id: u64,
    pub session: String,
    pub reason: Option<String>,
    /// Unix epoch milliseconds.
    pub since: u64,
}

/// How a hold ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HoldEnd {
    HandedBack(Option<String>),
    /// The user kept the desktop and told the session to stop waiting.
    Stopped,
    /// The session stopped waiting, its call cancelled.
    Forgotten,
    Closed,
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum HoldError {
    #[error("handoff needs a session to wait in")]
    NeedsSession,
    #[error("the user holds the desktop for another session")]
    OtherSession,
    #[error("hold {0} is not one this session handed to the user")]
    Unknown(u64),
}

/// Where the agent's pointer input last landed, in desktop pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AgentCursor {
    pub x: u16,
    pub y: u16,
    pub action: &'static str,
}

#[derive(Clone, Debug, Default)]
pub struct Control {
    pub generation: u64,
    pub owner: Owner,
    pub hold: Option<Hold>,
    pub cursor: Option<AgentCursor>,
    /// Counts the times the computer stopped, which ends its viewers.
    pub closed: u64,
    /// The holds that ended last, which a waiter that missed the moment still reads.
    ended: VecDeque<(Hold, HoldEnd)>,
    holds: u64,
    /// The agent's claims at this generation not yet done.
    claims: usize,
    /// The agent's clipboard writes running in the guest, which the user's input waits on.
    agent_writes: Writes,
    /// The user's clipboard writes running in the guest, which their hand-back waits on.
    user_writes: Writes,
}

/// One side's clipboard writes running in the guest.
#[derive(Clone, Copy, Debug, Default)]
struct Writes {
    running: usize,
    /// Whether what waits on them stopped waiting, so they are killed.
    cut: bool,
}

/// Whose clipboard write runs in the guest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Writer {
    Agent,
    User,
}

impl Writer {
    fn of(self, control: &mut Control) -> &mut Writes {
        match self {
            Self::Agent => &mut control.agent_writes,
            Self::User => &mut control.user_writes,
        }
    }

    fn read(self, control: &Control) -> Writes {
        match self {
            Self::Agent => control.agent_writes,
            Self::User => control.user_writes,
        }
    }
}

impl Control {
    fn bump(&mut self) {
        self.generation += 1;
        self.claims = 0;
    }

    fn end_hold(&mut self, end: HoldEnd) {
        if let Some(hold) = self.hold.take() {
            if self.ended.len() == ENDED_KEPT {
                self.ended.pop_front();
            }
            self.ended.push_back((hold, end));
        }
    }

    /// How `session`'s hold `id` ended. None while it still holds.
    fn outcome(&self, session: &str, id: u64) -> Result<Option<HoldEnd>, HoldError> {
        if let Some(hold) = self.hold.as_ref().filter(|hold| hold.id == id) {
            return match hold.session == session {
                true => Ok(None),
                false => Err(HoldError::OtherSession),
            };
        }
        self.ended
            .iter()
            .find(|(hold, _)| hold.id == id && hold.session == session)
            .map(|(_, end)| Some(end.clone()))
            .ok_or(HoldError::Unknown(id))
    }

    /// Lets the agent send one batch, answering the generation it was let through at.
    fn claim(&mut self, ticket: Option<u64>) -> Result<u64, Refusal> {
        if self.owner == Owner::User {
            return Err(Refusal::UserHolds);
        }
        if ticket.is_some_and(|ticket| ticket != self.generation) {
            return Err(Refusal::TookControl);
        }
        self.owner = Owner::Agent;
        self.claims += 1;
        Ok(self.generation)
    }

    fn take(&mut self) {
        if self.owner != Owner::User {
            self.owner = Owner::User;
            self.cursor = None;
            self.bump();
        }
    }
}

/// Why the agent may not send input now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The user took the desktop since the call was checked or its screenshot taken.
    TookControl,
    /// The user holds the desktop now.
    UserHolds,
}

/// The generation a batch was let through at, which a takeover or hand-back moves past.
#[derive(Clone)]
pub struct Fence {
    generation: u64,
    control: watch::Receiver<Control>,
    /// What the agent's written input left down, for the agent's fences.
    pressed: Option<Arc<Mutex<Pressed>>>,
}

impl Fence {
    /// Notes that `input` was written behind this fence, while it stands.
    pub fn wrote(&self, input: &Input) {
        if let Some(pressed) = &self.pressed {
            lock(pressed).wrote(input);
        }
    }

    pub fn lost(&self) -> bool {
        self.control.borrow().generation != self.generation
    }

    /// Resolves once the generation moved on.
    pub async fn moved(&mut self) {
        let generation = self.generation;
        let _ = self
            .control
            .wait_for(|control| control.generation != generation)
            .await;
    }

    /// The control while the fence stands. Holding it keeps any takeover from landing until it
    /// drops, so what is written meanwhile was written before the takeover.
    pub fn standing(&self) -> Option<watch::Ref<'_, Control>> {
        let control = self.control.borrow();
        (control.generation == self.generation).then_some(control)
    }
}

/// The agent's right to send one batch, lost the moment the user takes over. Dropped while the
/// generation stands, the last claim leaves the desktop free again.
pub struct Claim {
    fence: Fence,
    control: watch::Sender<Control>,
}

impl Claim {
    fn new(generation: u64, desk: Desk) -> Self {
        Self {
            fence: Fence {
                generation,
                control: desk.control.subscribe(),
                pressed: Some(desk.pressed),
            },
            control: desk.control,
        }
    }

    /// Counts a write into the guest the user's input waits on, refused once the user took the
    /// desktop.
    pub fn guest_write(&self) -> Result<GuestWrite, Refusal> {
        GuestWrite::counted(
            &self.control,
            Writer::Agent,
            self.fence.clone(),
            |control| control.generation == self.fence.generation,
        )
        .ok_or(Refusal::TookControl)
    }

    pub fn fence(&self) -> Fence {
        self.fence.clone()
    }

    pub fn lost(&self) -> bool {
        self.fence.lost()
    }

    /// Shows where the agent's pointer landed, unless the user took the desktop since.
    pub fn point(&self, cursor: AgentCursor) {
        let generation = self.fence.generation;
        self.control.send_if_modified(|control| {
            let held = control.generation == generation && control.owner == Owner::Agent;
            if held {
                control.cursor = Some(cursor);
            }
            held
        });
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let generation = self.fence.generation;
        self.control.send_if_modified(|control| {
            if control.generation != generation {
                return false;
            }
            control.claims = control.claims.saturating_sub(1);
            let freed = control.claims == 0 && control.owner == Owner::Agent;
            if freed {
                control.owner = Owner::Unclaimed;
            }
            freed
        });
    }
}

/// A clipboard write running in the guest behind `fence`: the agent's, which the user's input
/// waits on once they take the desktop, or the user's, which their hand-back waits on. It ends
/// when this drops, once the write ended or was killed.
pub struct GuestWrite {
    control: watch::Sender<Control>,
    writer: Writer,
    fence: Fence,
}

impl GuestWrite {
    /// Counts a write of `writer` behind `fence` while `allowed` lets it.
    fn counted(
        control: &watch::Sender<Control>,
        writer: Writer,
        fence: Fence,
        allowed: impl FnOnce(&Control) -> bool,
    ) -> Option<Self> {
        let mut counted = false;
        control.send_if_modified(|control| {
            counted = allowed(control);
            writer.of(control).running += usize::from(counted);
            false
        });
        counted.then(|| Self {
            control: control.clone(),
            writer,
            fence,
        })
    }

    /// Resolves once what waits for the write stopped waiting, so it must be killed.
    pub async fn cut(&self) {
        let writer = self.writer;
        let _ = self
            .control
            .subscribe()
            .wait_for(|control| writer.read(control).cut)
            .await;
    }

    /// The generation the write was let through at, which the guest's dispatch checks.
    pub fn fence(&self) -> Fence {
        self.fence.clone()
    }
}

impl Drop for GuestWrite {
    fn drop(&mut self) {
        let writer = self.writer;
        self.control.send_if_modified(|control| {
            let writes = writer.of(control);
            writes.running = writes.running.saturating_sub(1);
            let none = writes.running == 0;
            if none {
                writes.cut = false;
            }
            none
        });
    }
}

/// One desktop's control, and what the agent's written input left down on it.
#[derive(Clone)]
struct Desk {
    control: watch::Sender<Control>,
    pressed: Arc<Mutex<Pressed>>,
}

impl Default for Desk {
    fn default() -> Self {
        Self {
            control: watch::Sender::new(Control {
                generation: *FIRST_GENERATION,
                ..Control::default()
            }),
            pressed: Arc::default(),
        }
    }
}

/// The control of every desktop the server knows.
#[derive(Default)]
pub struct Controls {
    desks: Mutex<HashMap<ComputerId, Desk>>,
    /// The pending hold of each desktop a session handed to the user.
    holds: watch::Sender<HashMap<ComputerId, Hold>>,
}

impl Controls {
    fn desk(&self, computer: ComputerId) -> Desk {
        lock(&self.desks).entry(computer).or_default().clone()
    }

    fn sender(&self, computer: ComputerId) -> watch::Sender<Control> {
        self.desk(computer).control
    }

    pub fn watch(&self, computer: ComputerId) -> watch::Receiver<Control> {
        self.sender(computer).subscribe()
    }

    pub fn generation(&self, computer: ComputerId) -> u64 {
        self.sender(computer).borrow().generation
    }

    /// The pending hold of each desktop, as they begin and end.
    pub fn holds(&self) -> watch::Receiver<HashMap<ComputerId, Hold>> {
        self.holds.subscribe()
    }

    /// Tells the watchers of [`Self::holds`] the pending holds, once they changed. The snapshot
    /// is read under the channel's lock, so a later change never loses to an earlier snapshot.
    fn holds_changed(&self) {
        self.holds.send_if_modified(|told| {
            let pending: HashMap<ComputerId, Hold> = lock(&self.desks)
                .iter()
                .filter_map(|(computer, desk)| {
                    let hold = desk.control.borrow().hold.clone()?;
                    Some((*computer, hold))
                })
                .collect();
            let changed = *told != pending;
            *told = pending;
            changed
        });
    }

    /// The agent's claim on the desktop for one batch, refused while the user holds it and once
    /// the generation moved past `ticket`, the one its call was checked at.
    pub fn claim(&self, computer: ComputerId, ticket: Option<u64>) -> Result<Claim, Refusal> {
        let desk = self.desk(computer);
        let mut granted = Err(Refusal::UserHolds);
        desk.control.send_if_modified(|control| {
            let owner = control.owner;
            granted = control.claim(ticket);
            owner != control.owner
        });
        Ok(Claim::new(granted?, desk))
    }

    /// What lets go, before the user's `batch`, of the keys and buttons the agent's written input
    /// left down, as [`Pressed::release_before`] does.
    pub fn release_before(&self, computer: ComputerId, batch: &[Input]) -> Vec<Input> {
        lock(&self.desk(computer).pressed).release_before(batch)
    }

    /// Waits until `writer`'s clipboard writes into the guest end, at most [`WRITE_GRACE`], then
    /// has those still running killed and waits for that. The agent's are settled before the
    /// user's input, which a takeover refuses new ones of, and the user's before their
    /// hand-back, so none completes once the other side drives.
    pub async fn settle(&self, computer: ComputerId, writer: Writer) {
        self.settle_within(computer, writer, WRITE_GRACE).await;
    }

    async fn settle_within(&self, computer: ComputerId, writer: Writer, grace: Duration) {
        let sender = self.sender(computer);
        let mut control = sender.subscribe();
        let ended = |control: &Control| writer.read(control).running == 0;
        if timeout(grace, control.wait_for(ended)).await.is_ok() {
            return;
        }
        sender.send_if_modified(|control| {
            let writes = writer.of(control);
            writes.cut = writes.running > 0;
            writes.cut
        });
        if timeout(CUT_WAIT, control.wait_for(ended)).await.is_err() {
            tracing::warn!(%computer, ?writer, wait_secs = CUT_WAIT.as_secs(), "a clipboard write into the desktop was not killed in time");
        }
    }

    /// Counts the user's clipboard write into the guest while they hold the desktop at
    /// `generation`, the one the viewer was shown. None once they no longer do.
    pub fn user_write(&self, computer: ComputerId, generation: u64) -> Option<GuestWrite> {
        let sender = self.sender(computer);
        let fence = Fence {
            generation,
            control: sender.subscribe(),
            pressed: None,
        };
        GuestWrite::counted(&sender, Writer::User, fence, |control| {
            control.owner == Owner::User && control.generation == generation
        })
    }

    /// The fence the viewer's input is sent behind: while the user holds the desktop, never while
    /// the agent does. Input that `claims`, a press or typing, takes a desktop no one holds.
    pub fn user_input(&self, computer: ComputerId, claims: bool) -> Option<Fence> {
        let sender = self.sender(computer);
        let mut allowed = None;
        sender.send_if_modified(|control| {
            let took = claims && control.owner == Owner::Unclaimed;
            if took {
                control.take();
            }
            if control.owner == Owner::User {
                allowed = Some(control.generation);
            }
            took
        });
        allowed.map(|generation| Fence {
            generation,
            control: sender.subscribe(),
            pressed: None,
        })
    }

    pub fn take_over(&self, computer: ComputerId) {
        self.sender(computer).send_if_modified(|control| {
            let free = control.owner != Owner::User;
            control.take();
            free
        });
    }

    /// Gives the desktop back, unless the user does not hold it at `generation`, the one the
    /// viewer was shown, as when another viewer handed it back or took it since.
    pub fn hand_back(&self, computer: ComputerId, generation: u64, note: Option<String>) -> bool {
        let handed = self.sender(computer).send_if_modified(|control| {
            let held = control.owner == Owner::User && control.generation == generation;
            if held {
                control.owner = Owner::Unclaimed;
                control.end_hold(HoldEnd::HandedBack(note));
                control.bump();
            }
            held
        });
        self.holds_changed();
        handed
    }

    /// Lets the session waiting on `hold` go on without the desktop, which the user keeps.
    pub fn stop_waiting(&self, computer: ComputerId, hold: u64) -> bool {
        let stopped = self.sender(computer).send_if_modified(|control| {
            let pending = control.owner == Owner::User
                && control.hold.as_ref().is_some_and(|held| held.id == hold);
            if pending {
                control.end_hold(HoldEnd::Stopped);
            }
            pending
        });
        self.holds_changed();
        stopped
    }

    /// Hands the desktop to the user for `session` until they hand it back, and names the hold
    /// to wait on. With `resume`, the session's hold of that id, which may have ended. The
    /// session's own pending hold is answered again rather than replaced, and another session's
    /// is never ended.
    pub fn handoff(
        &self,
        computer: ComputerId,
        session: &str,
        reason: Option<String>,
        resume: Option<u64>,
    ) -> Result<u64, HoldError> {
        let mut answer = Err(HoldError::NeedsSession);
        self.sender(computer).send_if_modified(|control| {
            if let Some(id) = resume {
                answer = control.outcome(session, id).map(|_| id);
                return false;
            }
            if let Some(hold) = &control.hold {
                answer = match hold.session == session {
                    true => Ok(hold.id),
                    false => Err(HoldError::OtherSession),
                };
                return false;
            }
            control.holds += 1;
            control.hold = Some(Hold {
                id: control.holds,
                session: session.to_owned(),
                reason,
                since: epoch_millis(),
            });
            control.take();
            answer = Ok(control.holds);
            true
        });
        self.holds_changed();
        answer
    }

    /// How `session`'s hold `id` ended, waiting at most `within`. None while it still holds.
    pub async fn await_hand_back(
        &self,
        computer: ComputerId,
        session: &str,
        id: u64,
        within: Duration,
    ) -> Result<Option<HoldEnd>, HoldError> {
        let mut control = self.watch(computer);
        let ended = timeout(
            within,
            control.wait_for(|control| !matches!(control.outcome(session, id), Ok(None))),
        )
        .await;
        match ended {
            Ok(Ok(control)) => control.outcome(session, id),
            Ok(Err(_)) => Ok(Some(HoldEnd::Closed)),
            Err(_) => Ok(None),
        }
    }

    /// Ends `session`'s hold `id` once it stopped waiting for it, leaving the user in control.
    /// Without `id`, as when the session never heard which hold it asked for, ends the
    /// session's pending hold if it has one.
    pub fn forget_wait(
        &self,
        computer: ComputerId,
        session: &str,
        id: Option<u64>,
    ) -> Result<(), HoldError> {
        let mut answer = Ok(());
        self.sender(computer).send_if_modified(|control| {
            let pending = match id {
                Some(id) => {
                    answer = control.outcome(session, id).map(drop);
                    answer.is_ok() && control.hold.as_ref().is_some_and(|hold| hold.id == id)
                }
                None => control
                    .hold
                    .as_ref()
                    .is_some_and(|hold| hold.session == session),
            };
            if pending {
                control.end_hold(HoldEnd::Forgotten);
            }
            pending
        });
        self.holds_changed();
        answer
    }

    /// Frees the desktop of a computer that stopped, ending its hold.
    pub fn close(&self, computer: ComputerId) {
        let desk = self.desk(computer);
        *lock(&desk.pressed) = Pressed::default();
        desk.control.send_modify(|control| {
            control.owner = Owner::Unclaimed;
            control.cursor = None;
            control.end_hold(HoldEnd::Closed);
            control.closed += 1;
            control.bump();
        });
        self.holds_changed();
    }
}

/// Now, in Unix epoch milliseconds.
pub fn epoch_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use caudra_storage::id::ComputerId;
    use test_case::test_case;

    use super::{
        AgentCursor, Claim, Controls, FIRST_GENERATION, GENERATION_SHIFT, HoldEnd, HoldError,
        Owner, Refusal, Writer,
    };

    const SESSION: &str = "session";
    const OTHER_SESSION: &str = "other";
    const NOTE: &str = "done";
    const NO_WAIT: Duration = Duration::ZERO;
    const CURSOR: AgentCursor = AgentCursor {
        x: 1,
        y: 2,
        action: "click",
    };

    fn owner(controls: &Controls, computer: ComputerId) -> Owner {
        controls.watch(computer).borrow().owner
    }

    #[test]
    fn a_takeover_loses_the_agents_claim_and_refuses_its_old_ticket() {
        let controls = Controls::default();
        let computer = ComputerId::generate();
        let ticket = controls.generation(computer);
        let claim = controls.claim(computer, Some(ticket)).unwrap();

        controls.take_over(computer);

        assert!(claim.lost());
        assert_eq!(
            controls.claim(computer, None).err(),
            Some(Refusal::UserHolds)
        );
        assert!(controls.hand_back(computer, controls.generation(computer), None));
        assert_eq!(
            controls.claim(computer, Some(ticket)).err(),
            Some(Refusal::TookControl)
        );
        assert!(controls.claim(computer, None).is_ok());
    }

    #[test]
    fn a_takeover_between_granting_a_claim_and_making_it_loses_it() {
        let controls = Controls::default();
        let computer = ComputerId::generate();
        let desk = controls.desk(computer);
        let mut granted = None;
        desk.control
            .send_modify(|control| granted = Some(control.claim(None)));

        controls.take_over(computer);
        let claim = Claim::new(granted.unwrap().unwrap(), desk);

        assert!(claim.lost());
        assert!(claim.fence().standing().is_none());
    }

    #[test]
    fn the_last_claim_done_frees_the_desktop() {
        let controls = Controls::default();
        let computer = ComputerId::generate();
        let first = controls.claim(computer, None).unwrap();
        let second = controls.claim(computer, None).unwrap();

        drop(first);
        assert_eq!(owner(&controls, computer), Owner::Agent);
        drop(second);

        assert_eq!(owner(&controls, computer), Owner::Unclaimed);
        assert!(controls.user_input(computer, true).is_some());
    }

    #[test]
    fn a_claim_lost_to_a_takeover_leaves_the_user_holding() {
        let controls = Controls::default();
        let computer = ComputerId::generate();
        let claim = controls.claim(computer, None).unwrap();
        claim.point(CURSOR);

        controls.take_over(computer);
        claim.point(CURSOR);
        drop(claim);

        let control = controls.watch(computer).borrow().clone();
        assert_eq!((control.owner, control.cursor), (Owner::User, None));
    }

    #[test]
    fn viewer_input_takes_a_free_desktop_but_never_the_agents() {
        let controls = Controls::default();
        let computer = ComputerId::generate();

        assert!(controls.user_input(computer, false).is_none());
        let claim = controls.claim(computer, None).unwrap();
        assert!(controls.user_input(computer, true).is_none());
        drop(claim);
        let fence = controls.user_input(computer, true).unwrap();
        assert_eq!(owner(&controls, computer), Owner::User);
        assert!(controls.user_input(computer, false).is_some());

        assert!(controls.hand_back(computer, controls.generation(computer), None));
        assert!(fence.lost());
    }

    #[test]
    fn a_stale_hand_back_or_stop_is_ignored() {
        let controls = Controls::default();
        let computer = ComputerId::generate();
        let hold = controls.handoff(computer, SESSION, None, None).unwrap();
        let shown = controls.generation(computer);

        assert!(!controls.hand_back(computer, shown - 1, None));
        assert!(!controls.stop_waiting(computer, hold + 1));
        assert!(controls.hand_back(computer, shown, None));
        assert!(!controls.hand_back(computer, controls.generation(computer), None));
        assert!(!controls.stop_waiting(computer, hold));
    }

    #[tokio::test]
    async fn a_handoff_waits_until_the_user_hands_back() {
        let controls = Controls::default();
        let computer = ComputerId::generate();
        let hold = controls.handoff(computer, SESSION, None, None).unwrap();

        assert_eq!(controls.handoff(computer, SESSION, None, None), Ok(hold));
        assert_eq!(
            controls
                .await_hand_back(computer, SESSION, hold, NO_WAIT)
                .await,
            Ok(None)
        );
        controls.hand_back(
            computer,
            controls.generation(computer),
            Some(NOTE.to_owned()),
        );

        assert_eq!(
            controls
                .await_hand_back(computer, SESSION, hold, NO_WAIT)
                .await,
            Ok(Some(HoldEnd::HandedBack(Some(NOTE.to_owned()))))
        );
        assert_eq!(
            controls.handoff(computer, SESSION, None, Some(hold)),
            Ok(hold)
        );
    }

    #[test]
    fn another_sessions_handoff_never_ends_the_first() {
        let controls = Controls::default();
        let computer = ComputerId::generate();
        let first = controls.handoff(computer, SESSION, None, None).unwrap();

        assert_eq!(
            controls.handoff(computer, OTHER_SESSION, None, None),
            Err(HoldError::OtherSession)
        );
        assert_eq!(
            controls.forget_wait(computer, OTHER_SESSION, Some(first)),
            Err(HoldError::OtherSession)
        );
        assert_eq!(controls.forget_wait(computer, OTHER_SESSION, None), Ok(()));
        assert_eq!(
            controls
                .watch(computer)
                .borrow()
                .hold
                .as_ref()
                .map(|hold| hold.id),
            Some(first)
        );
    }

    #[test_case(HoldEnd::HandedBack(Some(NOTE.to_owned())) ; "the_user_handed_it_back")]
    #[test_case(HoldEnd::Stopped ; "the_user_stopped_the_wait")]
    #[test_case(HoldEnd::Forgotten ; "the_session_stopped_waiting")]
    #[test_case(HoldEnd::Closed ; "the_computer_stopped")]
    #[tokio::test]
    async fn an_ended_hold_answers_how_it_ended(end: HoldEnd) {
        let controls = Controls::default();
        let computer = ComputerId::generate();
        let mut holds = controls.holds();
        let hold = controls.handoff(computer, SESSION, None, None).unwrap();
        assert!(holds.has_changed().unwrap());
        let pending = holds.borrow_and_update()[&computer].clone();
        assert_eq!((pending.id, pending.session.as_str()), (hold, SESSION));

        match &end {
            HoldEnd::HandedBack(note) => {
                assert!(controls.hand_back(computer, controls.generation(computer), note.clone()));
            }
            HoldEnd::Stopped => assert!(controls.stop_waiting(computer, hold)),
            HoldEnd::Forgotten => controls.forget_wait(computer, SESSION, Some(hold)).unwrap(),
            HoldEnd::Closed => controls.close(computer),
        }

        assert!(holds.borrow_and_update().is_empty());

        assert_eq!(
            controls
                .await_hand_back(computer, SESSION, hold, NO_WAIT)
                .await,
            Ok(Some(end))
        );
        assert_eq!(
            controls
                .await_hand_back(computer, OTHER_SESSION, hold, NO_WAIT)
                .await,
            Err(HoldError::Unknown(hold))
        );
    }

    #[tokio::test]
    async fn a_session_that_never_heard_its_hold_forgets_it_by_session() {
        let controls = Controls::default();
        let computer = ComputerId::generate();
        let hold = controls.handoff(computer, SESSION, None, None).unwrap();

        controls.forget_wait(computer, SESSION, None).unwrap();

        assert_eq!(
            controls
                .await_hand_back(computer, SESSION, hold, NO_WAIT)
                .await,
            Ok(Some(HoldEnd::Forgotten))
        );
        assert_eq!(owner(&controls, computer), Owner::User);
    }

    #[test]
    fn generations_start_where_no_earlier_server_counted() {
        let computer = ComputerId::generate();

        assert_eq!(Controls::default().generation(computer), *FIRST_GENERATION);
        assert!(*FIRST_GENERATION < 1 << (u64::BITS - GENERATION_SHIFT));
    }

    #[test]
    fn a_clipboard_write_is_refused_once_the_user_took_the_desktop() {
        let controls = Controls::default();
        let computer = ComputerId::generate();
        let claim = controls.claim(computer, None).unwrap();

        controls.take_over(computer);

        assert_eq!(claim.guest_write().err(), Some(Refusal::TookControl));
    }

    #[tokio::test]
    async fn the_users_input_waits_for_a_clipboard_write_that_ends_in_time() {
        let controls = Controls::default();
        let computer = ComputerId::generate();
        let claim = controls.claim(computer, None).unwrap();
        let write = claim.guest_write().unwrap();
        controls.take_over(computer);

        let settling = controls.settle_within(computer, Writer::Agent, Duration::MAX);
        let ending = async {
            tokio::task::yield_now().await;
            drop(write);
        };
        tokio::join!(settling, ending);

        assert!(!controls.watch(computer).borrow().agent_writes.cut);
    }

    #[tokio::test]
    async fn the_users_input_cuts_a_clipboard_write_past_the_grace_and_waits_for_its_kill() {
        let controls = Controls::default();
        let computer = ComputerId::generate();
        let claim = controls.claim(computer, None).unwrap();
        let write = claim.guest_write().unwrap();
        let killed = AtomicBool::new(false);
        controls.take_over(computer);

        let settling = async {
            controls
                .settle_within(computer, Writer::Agent, NO_WAIT)
                .await;
            killed.load(Ordering::Relaxed)
        };
        let killing = async {
            write.cut().await;
            killed.store(true, Ordering::Relaxed);
            drop(write);
        };
        let (settled_after_the_kill, ()) = tokio::join!(settling, killing);

        assert!(settled_after_the_kill);
        assert!(!controls.watch(computer).borrow().agent_writes.cut);
    }

    #[test]
    fn the_users_clipboard_write_needs_the_generation_they_hold() {
        let controls = Controls::default();
        let computer = ComputerId::generate();
        let free = controls.generation(computer);
        assert!(controls.user_write(computer, free).is_none());
        controls.take_over(computer);
        let held = controls.generation(computer);

        let write = controls.user_write(computer, held).unwrap();
        controls.hand_back(computer, held, None);

        assert!(write.fence().lost());
        assert!(controls.user_write(computer, held).is_none());
    }

    #[tokio::test]
    async fn the_users_input_never_cuts_their_own_clipboard_write() {
        let controls = Controls::default();
        let computer = ComputerId::generate();
        controls.take_over(computer);
        let write = controls
            .user_write(computer, controls.generation(computer))
            .unwrap();

        controls
            .settle_within(computer, Writer::Agent, NO_WAIT)
            .await;

        let control = controls.watch(computer).borrow().clone();
        assert_eq!(control.user_writes.running, 1);
        assert!(!control.user_writes.cut);
        drop(write);
    }
}
