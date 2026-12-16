//! Who drives each desktop: the agent, the user who took over in the viewer, or no one. Every
//! takeover and hand-back moves the desktop's generation on, which refuses the agent input
//! approved, queued or aimed at a screenshot before it.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use caudra_storage::id::ComputerId;
use serde::Serialize;
use tokio::sync::watch;
use tokio::time::timeout;

use super::lock;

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
    Stopped,
    Closed,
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
    /// The hold that ended last, which a waiter that missed the moment still reads.
    pub ended: Option<(u64, HoldEnd)>,
    pub cursor: Option<AgentCursor>,
    /// Counts the times the computer stopped, which ends its viewers.
    pub closed: u64,
    holds: u64,
}

impl Control {
    fn bump(&mut self) {
        self.generation += 1;
    }

    fn end_hold(&mut self, end: HoldEnd) {
        if let Some(hold) = self.hold.take() {
            self.ended = Some((hold.id, end));
        }
    }

    fn outcome(&self, hold: u64) -> Option<HoldEnd> {
        match (&self.hold, &self.ended) {
            (Some(pending), _) if pending.id == hold => None,
            (_, Some((id, end))) if *id == hold => Some(end.clone()),
            _ => Some(HoldEnd::Stopped),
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

/// The agent's right to send one batch, lost the moment the user takes over.
pub struct Claim {
    generation: u64,
    control: watch::Receiver<Control>,
}

impl Claim {
    pub fn lost(&self) -> bool {
        self.control.borrow().generation != self.generation
    }

    /// Resolves once the user took over.
    pub async fn taken(&mut self) {
        let generation = self.generation;
        let _ = self
            .control
            .wait_for(|control| control.generation != generation)
            .await;
    }
}

/// The control of every desktop the server knows.
#[derive(Default)]
pub struct Controls {
    controls: Mutex<HashMap<ComputerId, watch::Sender<Control>>>,
}

impl Controls {
    fn sender(&self, computer: ComputerId) -> watch::Sender<Control> {
        lock(&self.controls).entry(computer).or_default().clone()
    }

    pub fn watch(&self, computer: ComputerId) -> watch::Receiver<Control> {
        self.sender(computer).subscribe()
    }

    pub fn generation(&self, computer: ComputerId) -> u64 {
        self.sender(computer).borrow().generation
    }

    /// The agent's claim on the desktop for one batch, refused while the user holds it and once
    /// the generation moved past `ticket`, the one its call was checked at.
    pub fn claim(&self, computer: ComputerId, ticket: Option<u64>) -> Result<Claim, Refusal> {
        let sender = self.sender(computer);
        let mut refusal = None;
        sender.send_if_modified(|control| {
            if control.owner == Owner::User {
                refusal = Some(Refusal::UserHolds);
            } else if ticket.is_some_and(|ticket| ticket != control.generation) {
                refusal = Some(Refusal::TookControl);
            }
            let claims = refusal.is_none() && control.owner != Owner::Agent;
            if claims {
                control.owner = Owner::Agent;
            }
            claims
        });
        match refusal {
            Some(refusal) => Err(refusal),
            None => Ok(Claim {
                generation: sender.borrow().generation,
                control: sender.subscribe(),
            }),
        }
    }

    /// Whether the viewer's input may reach the desktop: always while the user holds it, never
    /// while the agent does. Input that `claims`, a press or typing, takes a desktop no one holds.
    pub fn user_input(&self, computer: ComputerId, claims: bool) -> bool {
        let mut allowed = false;
        self.sender(computer)
            .send_if_modified(|control| match control.owner {
                Owner::User => {
                    allowed = true;
                    false
                }
                Owner::Agent => false,
                Owner::Unclaimed => {
                    allowed = claims;
                    if claims {
                        control.owner = Owner::User;
                        control.bump();
                    }
                    claims
                }
            });
        allowed
    }

    pub fn take_over(&self, computer: ComputerId) {
        self.sender(computer).send_modify(|control| {
            control.owner = Owner::User;
            control.cursor = None;
            control.bump();
        });
    }

    pub fn hand_back(&self, computer: ComputerId, note: Option<String>) {
        self.sender(computer).send_modify(|control| {
            control.owner = Owner::Unclaimed;
            control.end_hold(HoldEnd::HandedBack(note));
            control.bump();
        });
    }

    /// Lets the waiting session go on without the desktop, which the user keeps.
    pub fn stop_waiting(&self, computer: ComputerId) {
        self.sender(computer)
            .send_modify(|control| control.end_hold(HoldEnd::Stopped));
    }

    /// Hands the desktop to the user for `session` until they hand it back, and names the hold.
    /// The session's own pending hold is answered again rather than replaced.
    pub fn handoff(&self, computer: ComputerId, session: &str, reason: Option<String>) -> u64 {
        let mut id = 0;
        self.sender(computer).send_modify(|control| {
            if let Some(hold) = control.hold.as_ref().filter(|hold| hold.session == session) {
                id = hold.id;
                return;
            }
            control.end_hold(HoldEnd::Stopped);
            control.holds += 1;
            id = control.holds;
            control.hold = Some(Hold {
                id,
                session: session.to_owned(),
                reason,
                since: epoch_millis(),
            });
            control.owner = Owner::User;
            control.cursor = None;
            control.bump();
        });
        id
    }

    /// How hold `id` ended, waiting at most `within`. None while it still holds.
    pub async fn await_hand_back(
        &self,
        computer: ComputerId,
        id: u64,
        within: Duration,
    ) -> Option<HoldEnd> {
        let mut control = self.watch(computer);
        let ended = timeout(
            within,
            control.wait_for(|control| control.outcome(id).is_some()),
        )
        .await;
        match ended {
            Ok(Ok(control)) => control.outcome(id),
            Ok(Err(_)) => Some(HoldEnd::Closed),
            Err(_) => None,
        }
    }

    /// Ends hold `id` when its session stopped waiting for it, leaving the user in control.
    pub fn forget_wait(&self, computer: ComputerId, id: u64) {
        self.sender(computer).send_if_modified(|control| {
            let pending = control.hold.as_ref().is_some_and(|hold| hold.id == id);
            if pending {
                control.end_hold(HoldEnd::Stopped);
            }
            pending
        });
    }

    pub fn point(&self, computer: ComputerId, cursor: AgentCursor) {
        self.sender(computer)
            .send_modify(|control| control.cursor = Some(cursor));
    }

    /// Frees the desktop of a computer that stopped, ending its hold.
    pub fn close(&self, computer: ComputerId) {
        self.sender(computer).send_modify(|control| {
            control.owner = Owner::Unclaimed;
            control.cursor = None;
            control.end_hold(HoldEnd::Closed);
            control.closed += 1;
            control.bump();
        });
    }
}

fn epoch_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use caudra_storage::id::ComputerId;

    use super::{Controls, HoldEnd, Owner, Refusal};

    const SESSION: &str = "session";
    const OTHER_SESSION: &str = "other";
    const NOTE: &str = "done";
    const NO_WAIT: Duration = Duration::ZERO;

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
        controls.hand_back(computer, None);
        assert_eq!(
            controls.claim(computer, Some(ticket)).err(),
            Some(Refusal::TookControl)
        );
        assert!(controls.claim(computer, None).is_ok());
    }

    #[test]
    fn viewer_input_takes_a_free_desktop_but_never_the_agents() {
        let controls = Controls::default();
        let computer = ComputerId::generate();

        assert!(!controls.user_input(computer, false));
        let _claim = controls.claim(computer, None).unwrap();
        assert!(!controls.user_input(computer, true));
        controls.hand_back(computer, None);
        assert!(controls.user_input(computer, true));
        assert_eq!(controls.watch(computer).borrow().owner, Owner::User);
        assert!(controls.user_input(computer, false));
    }

    #[tokio::test]
    async fn a_handoff_waits_until_the_user_hands_back() {
        let controls = Controls::default();
        let computer = ComputerId::generate();
        let hold = controls.handoff(computer, SESSION, None);

        assert_eq!(controls.handoff(computer, SESSION, None), hold);
        assert_eq!(
            controls.await_hand_back(computer, hold, NO_WAIT).await,
            None
        );
        controls.hand_back(computer, Some(NOTE.to_owned()));

        assert_eq!(
            controls.await_hand_back(computer, hold, NO_WAIT).await,
            Some(HoldEnd::HandedBack(Some(NOTE.to_owned())))
        );
    }

    #[tokio::test]
    async fn another_sessions_handoff_stops_the_first_wait() {
        let controls = Controls::default();
        let computer = ComputerId::generate();
        let first = controls.handoff(computer, SESSION, None);

        controls.handoff(computer, OTHER_SESSION, None);

        assert_eq!(
            controls.await_hand_back(computer, first, NO_WAIT).await,
            Some(HoldEnd::Stopped)
        );
    }

    #[tokio::test]
    async fn closing_the_computer_ends_its_hold() {
        let controls = Controls::default();
        let computer = ComputerId::generate();
        let hold = controls.handoff(computer, SESSION, None);

        controls.close(computer);

        assert_eq!(
            controls.await_hand_back(computer, hold, NO_WAIT).await,
            Some(HoldEnd::Closed)
        );
        assert_eq!(controls.watch(computer).borrow().owner, Owner::Unclaimed);
    }
}
