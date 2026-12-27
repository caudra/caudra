//! The runtime side of consumer groups. A member claims work from the shared
//! history while it idles and offers the item to its next turn as a framed
//! assignment, renewing the lease for as long as it owns the item. A turn
//! that ends without reporting an outcome pauses the item, so no other member
//! repeats its effects unless a person retries it.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::convert::Infallible;
use std::mem;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use caudra_providers::{Message, PeerAssignment};
use caudra_storage::id::SpaceId;
use caudra_storage::messages::{WorkGroup, WorkItem, WorkOutcome, WorkState};
use caudra_storage::spaces::GENERAL;
use event_listener::{Event, EventListener};
use serde::{Deserialize, Serialize};
use smol::Timer;
use tracing::warn;

use super::commission::OwnedCommission;
use super::ledger::{
    Ledger, LedgerFailure, UNEXPECTED_ANSWER, WorkAdmission, WorkAnswer, WorkClaim, WorkOp, picked,
};
use super::screening::{Judgement, ScreenKey};
use super::{
    Delivery, HELD_SCREENED, PeerHost, PeerSession, PolicyHold, Route, Sender, SessionInner,
    SessionState, WireMode, WorkCursor, WorkReported, lock, policy_hold, valid_label, wall_ms,
};
use crate::{AgentMode, DoneReason};

pub const MAX_MEMBERSHIPS: usize = 8;
pub const MAX_OUTCOME_BYTES: usize = 4 * 1024;
/// How often an owner renews its lease, well inside the lease itself.
pub(super) const HEARTBEAT: Duration = Duration::from_secs(20);
/// How often an idle member looks for work it may take.
pub const WORK_POLL: Duration = Duration::from_secs(3);
const MAX_OWNED: u32 = 16;
const MAX_NOTICES: usize = 16;
/// Outcomes kept for a runtime that takes them; older ones give way.
const MAX_REPORTS: usize = 64;
pub const INVALID_GROUP: &str = "Consumer group names use 1 to 32 lowercase letters, digits, and hyphens, starting with a letter or digit";
pub const TOO_MANY_MEMBERSHIPS: &str = "A session joins at most 8 consumer groups";
pub const NOT_MEMBER: &str = "This session is not a member of that consumer group";
pub const INVALID_OUTCOME: &str = "A work outcome needs at most 4 KiB of text";
pub const COMPLETION_REQUIRED: &str =
    "Completion required: the turn ended without reporting an outcome";
pub const PAUSED_BY_CANCEL: &str = "The user cancelled the turn working on it";
pub(super) const TURN_LIMIT: &str = "The turn working on it reached its turn limit";
pub(super) const TURN_FAILED: &str = "The turn working on it failed";
pub(super) const SESSION_CLOSED: &str = "Its session closed while working on it";
const PAUSE_UNCONFIRMED: &str = "Could not record the pause of work";
pub const HELD_SCREENED_WORK: &str = "Content screening found possible instructions to an agent; retry it to hand it to a member with a caution";
pub(super) const HELD_UNSCREENED_WORK: &str =
    "Content screening could not check all of it; retry it to hand it to a member with a caution";
pub(super) const HELD_SCRIPT_WORK: &str = "Automatic delivery takes a script's or webhook's work only once content screening finds it clean; retry it to hand it to a member";
/// Why screening parks work for its owner, whose retry releases it.
const SCREENING_PAUSES: [&str; 3] = [HELD_SCREENED_WORK, HELD_UNSCREENED_WORK, HELD_SCRIPT_WORK];

/// How far this registration's assignment has come.
#[derive(Debug, PartialEq, Eq)]
enum Stage {
    /// Claimed from the history, waiting for content screening of its
    /// message before any turn may take it in.
    Screening(ScreenKey),
    /// Claimed from the history, waiting for a turn to take it in.
    Offered,
    /// In the claim of a turn taking it in.
    Claimed(u64),
    /// In the conversation.
    Started,
    /// Its turn was cancelled or its session closed, for the reason given;
    /// the item pauses once that turn stops.
    Pausing(&'static str),
}

impl Stage {
    /// Whether a turn took the work in.
    fn taken(&self) -> bool {
        matches!(self, Self::Claimed(_) | Self::Started | Self::Pausing(_))
    }
}

pub(super) struct OwnedWork {
    item: WorkItem,
    token: String,
    stage: Stage,
    lease_until_ms: u64,
    sender: Sender,
    observation: Message,
    /// Its owner retried it after screening parked it.
    released: bool,
}

impl OwnedWork {
    /// Whether screening no longer stands in its way: it found the message
    /// clean, has not finished, or the owner released it.
    fn cleared(&self) -> bool {
        self.released
            || self
                .observation
                .peer_event
                .as_ref()
                .is_none_or(|origin| origin.screening.is_none())
    }
}

/// What became of a registration's work, as one reader takes it, the oldest giving way.
#[derive(Default)]
struct WorkLog {
    notices: VecDeque<WorkNotice>,
    reports: VecDeque<WorkReported>,
}

impl WorkLog {
    fn notice(&mut self, notice: WorkNotice) {
        if self.notices.len() == MAX_NOTICES {
            self.notices.pop_front();
        }
        self.notices.push_back(notice);
    }

    fn report(&mut self, report: WorkReported) {
        if self.reports.len() == MAX_REPORTS {
            self.reports.pop_front();
        }
        self.reports.push_back(report);
    }
}

/// What became of a registration's work since one reader began to follow it, kept for that
/// reader alone, so it never takes what the session's own tab or another reader takes.
#[derive(Clone, Default)]
pub struct WorkTap(Arc<TapInner>);

#[derive(Default)]
struct TapInner {
    log: Mutex<WorkLog>,
    logged: Event,
}

impl WorkTap {
    /// The notices and reports since the last call, oldest first.
    pub fn take(&self) -> (Vec<WorkNotice>, Vec<WorkReported>) {
        let mut log = lock(&self.0.log);
        (
            log.notices.drain(..).collect(),
            log.reports.drain(..).collect(),
        )
    }

    /// Whether a notice or report waits to be taken.
    pub fn pending(&self) -> bool {
        let log = lock(&self.0.log);
        !log.notices.is_empty() || !log.reports.is_empty()
    }

    /// Resolves once a notice or report lands. Listen before taking, so one landing in between
    /// still wakes the listener.
    pub fn logged(&self) -> EventListener {
        self.0.logged.listen()
    }

    /// Logs `entry` unless the reader let go of the tap, answering whether it still follows.
    fn log(tap: &Weak<TapInner>, entry: impl FnOnce(&mut WorkLog)) -> bool {
        let Some(tap) = tap.upgrade() else {
            return false;
        };
        entry(&mut lock(&tap.log));
        tap.logged.notify(usize::MAX);
        true
    }
}

/// The consumer-group work of one registration.
#[derive(Default)]
pub(super) struct Assignments {
    owned: Option<OwnedWork>,
    log: WorkLog,
    /// The readers following the work besides the session's own tab.
    taps: Vec<Weak<TapInner>>,
    /// A notice asked the turn working on the item to stop, and the runtime has not stopped it.
    stop: bool,
    /// Guidance asked the turn working on the commission to stop its step.
    interrupt: bool,
    /// The runtime stopped a turn for guidance, whose end keeps wakes on.
    interrupted: bool,
    acquiring: bool,
    polled: Option<Instant>,
    /// Disconnects once the history answers the pause a cancellation asked
    /// for, which the cancelled turn settles after.
    pausing: Option<flume::Receiver<Infallible>>,
    /// The commission this registration holds the lease on.
    pub(super) commission: Option<OwnedCommission>,
}

/// What became of this session's work, for its person rather than its model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkNotice {
    pub text: String,
    /// The turn working on the item should stop: another member may take the
    /// item over.
    pub stop: bool,
}

/// What a person may do to a work item, whichever member it was queued for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkAction {
    /// Queues a paused, failed, or cancelled item again with fresh attempts.
    Retry,
    /// Holds a queued item until a person retries it.
    Pause,
    /// Gives up on an item no member is working on.
    Cancel,
}

/// Work this session holds or paused, as its model sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssignedWork {
    pub work: String,
    pub group: String,
    pub state: String,
    pub attempt: u32,
    pub max_attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    pub publisher: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
}

impl From<&WorkItem> for AssignedWork {
    fn from(item: &WorkItem) -> Self {
        Self {
            work: item.name.clone(),
            group: item.group.clone(),
            state: item.state.as_str().into(),
            attempt: item.attempts,
            max_attempts: item.max_attempts,
            topic: item.message.message.audience.topic().map(str::to_owned),
            publisher: item.message.message.sender.name.clone(),
            reason: item.reason.clone(),
            result: item.result.clone(),
        }
    }
}

/// A work item as a person's retry, pause, or cancellation left it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedWork {
    pub item: AssignedWork,
    /// A retried item had claims before, so its next member may repeat
    /// effects those claims already had.
    pub repeats_claims: bool,
}

/// Pending work of one of this session's groups that its inbound policy
/// passes over for one reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkippedWork {
    pub group: String,
    pub hold: PolicyHold,
    pub count: u64,
}

/// Counts each group's passed-over items by reason.
pub(super) fn tally(skipped: Vec<(String, PolicyHold)>) -> Vec<SkippedWork> {
    let mut counts: BTreeMap<(String, PolicyHold), u64> = BTreeMap::new();
    for key in skipped {
        *counts.entry(key).or_insert(0) += 1;
    }
    counts
        .into_iter()
        .map(|((group, hold), count)| SkippedWork { group, hold, count })
        .collect()
}

impl WorkAdmission {
    /// Whether the session `route` names may take `item`.
    pub(super) fn admits(&self, item: &WorkItem, route: &Route) -> bool {
        self.publisher(item, route)
            .is_some_and(|sender| policy_hold(&self.inbound, &sender, self.screens).is_none())
    }

    /// Why the inbound policy passes over `item`, if it does.
    pub(super) fn passes_over(&self, item: &WorkItem, route: &Route) -> Option<PolicyHold> {
        self.publisher(item, route)
            .and_then(|sender| policy_hold(&self.inbound, &sender, self.screens))
    }

    /// The publisher of `item`, unless it is a ReadOnly session, whose work
    /// no member takes.
    fn publisher(&self, item: &WorkItem, route: &Route) -> Option<Sender> {
        Delivery::from_history(item.message.clone(), route)
            .map(|delivery| delivery.sender)
            .filter(|sender| sender.mode != WireMode::ReadOnly)
    }
}

impl Assignments {
    /// Whether an item waits for a turn to take it in.
    pub(super) fn offered(&self) -> bool {
        self.owned
            .as_ref()
            .is_some_and(|work| work.stage == Stage::Offered)
    }

    /// Puts offered work in claim `claim_id` and returns its framed assignment.
    pub(super) fn claim(&mut self, claim_id: u64) -> Option<Message> {
        let work = self
            .owned
            .as_mut()
            .filter(|work| work.stage == Stage::Offered)?;
        work.stage = Stage::Claimed(claim_id);
        Some(work.observation.clone())
    }

    /// Settles the work in claim `claim_id`: in the conversation once
    /// `taken`, else offered again.
    pub(super) fn settle_claim(&mut self, claim_id: u64, taken: bool) {
        if let Some(work) = self
            .owned
            .as_mut()
            .filter(|work| work.stage == Stage::Claimed(claim_id))
        {
            work.stage = if taken {
                Stage::Started
            } else {
                Stage::Offered
            };
        }
    }

    /// Whether claimed work waits for content screening.
    #[cfg(all(test, unix))]
    pub(super) fn screening(&self) -> bool {
        self.owned
            .as_ref()
            .is_some_and(|work| matches!(work.stage, Stage::Screening(_)))
    }

    fn owns(&self, token: &str) -> bool {
        self.owned.as_ref().is_some_and(|work| work.token == token)
    }

    /// The name and token of the work a turn took in.
    fn taken(&self) -> Option<(String, String)> {
        self.owned
            .as_ref()
            .filter(|work| work.stage.taken())
            .map(|work| (work.item.name.clone(), work.token.clone()))
    }

    pub(super) fn notify(&mut self, text: String, stop: bool) {
        let notice = WorkNotice { text, stop };
        self.taps
            .retain(|tap| WorkTap::log(tap, |log| log.notice(notice.clone())));
        self.log.notice(notice);
        self.stop |= stop;
    }

    pub(super) fn interrupt(&mut self, text: String) {
        self.notify(text, false);
        self.interrupt = true;
    }

    fn record(&mut self, report: WorkReported) {
        self.taps
            .retain(|tap| WorkTap::log(tap, |log| log.report(report.clone())));
        self.log.report(report);
    }
}

impl SessionState {
    /// Whether this registration may look for work now.
    fn can_take_work(&self) -> bool {
        self.open
            && !self.groups.is_empty()
            && self.work.owned.is_none()
            && self.reports_work()
            && self.approval_blocker().is_none()
    }

    /// Whether this registration's agent may report how work went, which a
    /// read-only one may not, so it would only stall the items it took.
    fn reports_work(&self) -> bool {
        !matches!(self.descriptor.mode, AgentMode::ReadOnly)
    }

    /// Whether this registration may take work from `sender`, as its
    /// inbound policy stands and once screening `cleared` its message.
    fn admits_work(&self, sender: &Sender, cleared: bool) -> bool {
        self.approval_blocker().is_none()
            && self.reports_work()
            && sender.mode != WireMode::ReadOnly
            && policy_hold(&self.descriptor.inbound, sender, cleared).is_none()
    }

    fn admission(&self) -> WorkAdmission {
        WorkAdmission {
            inbound: self.descriptor.inbound.clone(),
            screens: self.screening().is_some(),
        }
    }

    /// Returns offered work this registration may no longer take to the
    /// queue, so another member may take it.
    pub(super) fn reevaluate_work(&mut self) {
        let release = self.work.owned.as_ref().is_some_and(|work| {
            !work.stage.taken()
                && (!self.open
                    || !self.groups.contains(&work.item.group)
                    || !self.admits_work(&work.sender, work.cleared()))
        });
        if release {
            self.release_offered();
        }
    }

    /// Returns offered work no turn took in to the queue without spending
    /// one of its attempts.
    fn release_offered(&mut self) {
        if let Some(work) = self.work.owned.take_if(|work| !work.stage.taken()) {
            self.ledger.report(WorkOp::Release {
                work: work.item.name,
                token: work.token,
            });
        }
    }

    /// Settles the work waiting for screening of the message `key` names:
    /// offered under its label, or paused for its owner when screening
    /// holds it. False when this registration has no such work.
    pub(super) fn screened_work(&mut self, key: &ScreenKey, judgement: Judgement) -> bool {
        let inbound = &self.descriptor.inbound;
        let Some(work) = self
            .work
            .owned
            .as_mut()
            .filter(|work| matches!(&work.stage, Stage::Screening(waiting) if waiting == key))
        else {
            return false;
        };
        if let Some(origin) = work.observation.peer_event.as_mut() {
            origin.screening = judgement.screening;
        }
        let parked = if work.released {
            None
        } else if let Some(hold) = judgement.hold {
            Some(if hold == HELD_SCREENED {
                HELD_SCREENED_WORK
            } else {
                HELD_UNSCREENED_WORK
            })
        } else {
            (policy_hold(inbound, &work.sender, work.cleared()) == Some(PolicyHold::Script))
                .then_some(HELD_SCRIPT_WORK)
        };
        match parked {
            Some(reason) => self.park_work(reason),
            None => {
                work.stage = Stage::Offered;
                self.reevaluate_work();
            }
        }
        true
    }

    /// Pauses claimed work for its owner, whose retry releases it, rather
    /// than returning it to a queue that would only hand it out again.
    fn park_work(&mut self, reason: &'static str) {
        let Some(work) = self.work.owned.take() else {
            return;
        };
        let (group, name) = (work.item.group, work.item.name);
        self.ledger.report(WorkOp::Pause {
            work: name.clone(),
            token: work.token,
            stopped: true,
            reason: reason.into(),
        });
        self.work
            .record(WorkReported::paused(group.clone(), name.clone(), reason));
        self.work.notify(
            format!("Held work {name} of group {group}: {reason}"),
            false,
        );
    }

    /// Settles the work of a registration that is closing: offered work
    /// returns to the queue, and work a turn took in pauses, keeping its
    /// lease while that turn may still run. Answers the commission it let go.
    pub(super) fn close_work(&mut self) -> Option<OwnedCommission> {
        self.release_offered();
        let released = self.work.commission.take();
        let busy = self.descriptor.busy;
        let Some(work) = self
            .work
            .owned
            .as_mut()
            .filter(|work| matches!(work.stage, Stage::Claimed(_) | Stage::Started))
        else {
            return released;
        };
        let (name, token) = (work.item.name.clone(), work.token.clone());
        if busy {
            work.stage = Stage::Pausing(SESSION_CLOSED);
        } else {
            let group = work.item.group.clone();
            self.work.owned = None;
            self.work
                .record(WorkReported::paused(group, name.clone(), SESSION_CLOSED));
        }
        self.ledger.report(WorkOp::Pause {
            work: name,
            token,
            stopped: !busy,
            reason: SESSION_CLOSED.into(),
        });
        released
    }
}

/// Validates a consumer group name: lowercase letters, digits and hyphens.
pub fn parse_group(value: &str) -> Result<String, String> {
    if valid_label(value) {
        Ok(value.to_owned())
    } else {
        Err(INVALID_GROUP.into())
    }
}

pub(super) fn check_memberships(groups: &[String]) -> Result<(), String> {
    if groups.len() > MAX_MEMBERSHIPS {
        return Err(TOO_MANY_MEMBERSHIPS.into());
    }
    let unique: HashSet<_> = groups.iter().collect();
    if unique.len() != groups.len() || !groups.iter().all(|group| valid_label(group)) {
        return Err(INVALID_GROUP.into());
    }
    Ok(())
}

fn check_outcome(outcome: &WorkOutcome) -> Result<(), String> {
    let text = match outcome {
        WorkOutcome::Completed(summary) => summary.as_deref().unwrap_or_default(),
        WorkOutcome::Retry(reason) | WorkOutcome::Failed(reason) => reason,
    };
    if text.len() > MAX_OUTCOME_BYTES {
        return Err(INVALID_OUTCOME.into());
    }
    Ok(())
}

/// Why a turn that took work in ended without reporting an outcome.
/// `ending` is `None` when the turn failed.
fn pause_reason(stage: &Stage, ending: Option<DoneReason>) -> &'static str {
    match (stage, ending) {
        (Stage::Pausing(reason), _) => reason,
        (_, Some(DoneReason::Cancelled)) => PAUSED_BY_CANCEL,
        (_, Some(DoneReason::EndTurn | DoneReason::MaxTokens | DoneReason::Refusal)) => {
            COMPLETION_REQUIRED
        }
        (_, Some(DoneReason::MaxTurns)) => TURN_LIMIT,
        (_, None) => TURN_FAILED,
    }
}

/// Whether screening paused work for `reason`, so a person's retry of it
/// released it.
pub fn parked_by_screening(reason: &str) -> bool {
    SCREENING_PAUSES.contains(&reason)
}

/// The items of a work answer that lists some.
fn items(answer: WorkAnswer) -> Option<Vec<WorkItem>> {
    match answer {
        WorkAnswer::Items { items, .. } => Some(items),
        _ => None,
    }
}

/// Renews the lease of the work `token` claimed while `session` owns it.
fn heartbeat(session: Weak<SessionInner>, token: String) {
    smol::spawn(async move {
        loop {
            Timer::after(HEARTBEAT).await;
            let Some(session) = session.upgrade() else {
                return;
            };
            if !PeerSession(session).renew_work(&token).await {
                return;
            }
        }
    })
    .detach();
}

impl PeerSession {
    pub(super) fn ledger(&self) -> Ledger {
        lock(&self.0.state).ledger.clone()
    }

    /// The consumer groups this session takes work from.
    pub fn groups(&self) -> Vec<String> {
        lock(&self.0.state).groups.clone()
    }

    /// Whether this session takes work from any consumer group.
    pub fn in_groups(&self) -> bool {
        !lock(&self.0.state).groups.is_empty()
    }

    /// Joins the existing consumer group `name`, under the policy its creator
    /// set. A missing group is an error rather than an empty group.
    pub async fn join_group(&self, name: &str) -> Result<(), String> {
        let name = parse_group(name)?;
        {
            let state = lock(&self.0.state);
            state.ensure_open()?;
            if state.groups.contains(&name) {
                return Ok(());
            }
            if state.groups.len() >= MAX_MEMBERSHIPS {
                return Err(TOO_MANY_MEMBERSHIPS.into());
            }
        }
        let checked = self.ledger().work(WorkOp::Check {
            space: None,
            groups: vec![name.clone()],
        });
        picked(checked.await, |answer| {
            matches!(answer, WorkAnswer::Done).then_some(())
        })?;
        let mut state = lock(&self.0.state);
        state.ensure_open()?;
        if !state.groups.contains(&name) {
            if state.groups.len() >= MAX_MEMBERSHIPS {
                return Err(TOO_MANY_MEMBERSHIPS.into());
            }
            state.groups.push(name);
            state.work.polled = None;
        }
        self.0.host.changed.notify(usize::MAX);
        Ok(())
    }

    /// Stops taking new work from `name`. Work a turn already took in stays
    /// this session's until it reports an outcome.
    pub fn leave_group(&self, name: &str) -> Result<(), String> {
        let mut state = lock(&self.0.state);
        state.ensure_open()?;
        if !state.groups.iter().any(|group| group == name) {
            return Err(NOT_MEMBER.into());
        }
        state.groups.retain(|group| group != name);
        state.reevaluate_work();
        self.0.host.changed.notify(usize::MAX);
        Ok(())
    }

    /// Looks for work in the background, at most every `WORK_POLL`, while
    /// this session has room for an assignment. Claimed work then waits for
    /// a turn as a message does.
    pub fn poll_work(&self) {
        let now = Instant::now();
        {
            let mut state = lock(&self.0.state);
            if state.work.acquiring
                || !state.can_take_work()
                || state
                    .work
                    .polled
                    .is_some_and(|at| now.saturating_duration_since(at) < WORK_POLL)
            {
                return;
            }
            state.work.acquiring = true;
            state.work.polled = Some(now);
        }
        let session = self.clone();
        smol::spawn(async move {
            if let Err(error) = session.acquire_work().await {
                warn!(%error, "claiming consumer group work failed");
            }
            lock(&session.0.state).work.acquiring = false;
        })
        .detach();
    }

    /// Returns work no turn took in to the queue, for a session that cannot
    /// start a turn for it now, so it never holds an item it is not working on.
    pub fn release_offered_work(&self) {
        lock(&self.0.state).release_offered();
    }

    /// Claims the oldest item of this session's groups that it may take, and
    /// offers it to the next turn once content screening lets it. False when
    /// there was none to take, screening parked it for the owner, or the
    /// session cannot take work now.
    pub async fn acquire_work(&self) -> Result<bool, String> {
        let claiming = {
            let state = lock(&self.0.state);
            if !state.can_take_work() {
                return Ok(false);
            }
            state.ledger.work(WorkOp::Claim {
                name: state.descriptor.name.clone(),
                handle: state.claimed_handle(),
                groups: state.groups.clone(),
                admission: state.admission(),
            })
        };
        let claimed = picked(claiming.await, |answer| match answer {
            WorkAnswer::Claimed { claim } => Some(claim),
            _ => None,
        })?;
        let Some(claim) = claimed else {
            return Ok(false);
        };
        let WorkClaim {
            item,
            token,
            released,
        } = *claim;
        let mut state = lock(&self.0.state);
        let cleared = released || state.screening().is_some();
        let delivery =
            Delivery::from_history(item.message.clone(), &self.0.route).filter(|delivery| {
                state.can_take_work()
                    && state.groups.contains(&item.group)
                    && state.admits_work(&delivery.sender, cleared)
            });
        let naming = delivery.map(|delivery| (state.naming(&delivery), delivery));
        let Some((Ok(naming), delivery)) = naming else {
            state.ledger.report(WorkOp::Release {
                work: item.name,
                token,
            });
            return Ok(false);
        };
        let origin = naming.origin(
            &delivery,
            None,
            Some(PeerAssignment {
                group: item.group.clone(),
                work: item.name.clone(),
                attempt: item.attempts,
                max_attempts: item.max_attempts,
            }),
            state.sender_machine(&delivery.sender),
        );
        state.bind_names(naming);
        let key = ScreenKey::of(&delivery);
        let judgement = self.0.judgement(&state, &delivery);
        state.work.owned = Some(OwnedWork {
            lease_until_ms: item.lease_until_ms.unwrap_or_default(),
            observation: Message::peer_observation(delivery.text, origin),
            sender: delivery.sender,
            item,
            token: token.clone(),
            stage: Stage::Screening(key.clone()),
            released,
        });
        if let Some(judgement) = judgement {
            state.screened_work(&key, judgement);
        }
        let owned = state.work.owned.is_some();
        drop(state);
        if owned {
            heartbeat(Arc::downgrade(&self.0), token);
        }
        self.0.host.changed.notify(usize::MAX);
        Ok(owned)
    }

    /// Extends the lease of the work `token` claimed. False once this
    /// registration closed or no longer owns that work, which ends its
    /// heartbeat: closing paused the work, so its lease may lapse.
    async fn renew_work(&self, token: &str) -> bool {
        let name = {
            let state = lock(&self.0.state);
            match &state.work.owned {
                Some(work) if state.open && work.token == token => work.item.name.clone(),
                _ => return false,
            }
        };
        let renewal = self
            .ledger()
            .work(WorkOp::Renew {
                work: name.clone(),
                token: token.to_owned(),
            })
            .await;
        let mut state = lock(&self.0.state);
        let Some(work) = state.work.owned.as_mut().filter(|work| work.token == token) else {
            return false;
        };
        let lost = match renewal {
            Ok(WorkAnswer::Renewed { until_ms }) => {
                work.lease_until_ms = until_ms;
                return true;
            }
            Err(LedgerFailure::Refused { reason }) => reason,
            Err(LedgerFailure::Unavailable { reason } | LedgerFailure::Failed { reason })
                if wall_ms() < work.lease_until_ms =>
            {
                warn!(%reason, work = %name, "renewing a work lease failed");
                return true;
            }
            Err(LedgerFailure::Unavailable { reason } | LedgerFailure::Failed { reason }) => reason,
            Ok(_) => UNEXPECTED_ANSWER.into(),
        };
        let stop = work.stage.taken();
        let group = work.item.group.clone();
        state.work.owned = None;
        if stop {
            state.work.notify(
                format!(
                    "Lost work {name} of group {group}: {lost}. Stopping the turn working on it."
                ),
                true,
            );
        }
        self.0.host.changed.notify(usize::MAX);
        false
    }

    /// Reports how the work named `work` went: the item a turn of this
    /// session took in, or one it owned before it paused. Repeating a
    /// completion is harmless.
    pub async fn report_work(
        &self,
        work: &str,
        outcome: WorkOutcome,
    ) -> Result<AssignedWork, String> {
        check_outcome(&outcome)?;
        let (finishing, token) = {
            let state = lock(&self.0.state);
            state.ensure_open()?;
            let token = state
                .work
                .taken()
                .filter(|(name, _)| name == work)
                .map(|(_, token)| token);
            let finishing = state.ledger.work(WorkOp::Finish {
                work: work.to_owned(),
                token: token.clone(),
                outcome,
            });
            (finishing, token)
        };
        let reported = match finishing.await {
            Err(LedgerFailure::Unavailable { reason } | LedgerFailure::Failed { reason }) => {
                return Err(reason);
            }
            reported => reported,
        };
        let mut state = lock(&self.0.state);
        if let Some(token) = token
            && state.work.owns(&token)
        {
            state.work.owned = None;
            self.0.host.changed.notify(usize::MAX);
        }
        let item = picked(reported, |answer| match answer {
            WorkAnswer::Item { item } => Some(*item),
            _ => None,
        })?;
        if let Some(report) = WorkReported::reported(&item) {
            state.work.record(report);
        }
        Ok(AssignedWork::from(&item))
    }

    /// The name of the work a turn of this session took in and has not
    /// reported yet.
    pub fn taken_work(&self) -> Option<String> {
        lock(&self.0.state).work.taken().map(|(name, _)| name)
    }

    /// The work a turn of this session took in, then the paused work it last
    /// owned, newest first.
    pub async fn owned_work(&self) -> Result<Vec<AssignedWork>, String> {
        let current = {
            let state = lock(&self.0.state);
            state.ensure_open()?;
            state.work.taken().map(|(name, _)| name)
        };
        let owned = self.ledger().work(WorkOp::Owned {
            states: vec![WorkState::Leased, WorkState::Pausing, WorkState::Paused],
            limit: MAX_OWNED,
        });
        let items = picked(owned.await, items)?;
        let mut owned: Vec<_> = items
            .iter()
            .filter(|item| item.state == WorkState::Paused || current.as_ref() == Some(&item.name))
            .map(AssignedWork::from)
            .collect();
        owned.sort_by_key(|work| current.as_ref() != Some(&work.work));
        Ok(owned)
    }

    /// Records, before a cancellation reaches the turn working on this
    /// session's work, that the item pauses rather than returning to the
    /// queue. Offered work no turn took in returns to the queue instead. The
    /// pause is queued before this returns, and the turn settles only once
    /// it is answered, so the caller may cancel the turn without awaiting it.
    pub fn request_pause(&self) -> impl Future<Output = Result<(), String>> + Send + 'static {
        let (answered, unanswered) = flume::bounded::<Infallible>(0);
        let queued = {
            let mut state = lock(&self.0.state);
            state.release_offered();
            let taken = state
                .work
                .owned
                .as_mut()
                .filter(|work| matches!(work.stage, Stage::Claimed(_) | Stage::Started))
                .map(|work| {
                    work.stage = Stage::Pausing(PAUSED_BY_CANCEL);
                    (work.item.name.clone(), work.token.clone())
                });
            taken.map(|(name, token)| {
                state.work.pausing = Some(unanswered);
                let pause = state.ledger.work(WorkOp::Pause {
                    work: name.clone(),
                    token: token.clone(),
                    stopped: false,
                    reason: PAUSED_BY_CANCEL.into(),
                });
                (name, token, pause)
            })
        };
        let session = Arc::clone(&self.0);
        async move {
            let Some((name, token, pause)) = queued else {
                return Ok(());
            };
            let outcome = match pause.await {
                Ok(_) => Ok(()),
                Err(LedgerFailure::Refused { reason }) => {
                    let mut state = lock(&session.state);
                    if state.work.owns(&token) {
                        state.work.owned = None;
                    }
                    Err(reason)
                }
                Err(LedgerFailure::Unavailable { reason } | LedgerFailure::Failed { reason }) => {
                    Err(format!("{PAUSE_UNCONFIRMED} {name}: {reason}"))
                }
            };
            drop(answered);
            outcome
        }
    }

    /// Pauses the work the ended turn took in without reporting an outcome,
    /// so it waits for a person instead of another member. `ending` is
    /// `None` when the turn failed.
    pub async fn settle_work(&self, ending: Option<DoneReason>) {
        let pausing = lock(&self.0.state).work.pausing.take();
        if let Some(pausing) = pausing {
            let _ = pausing.recv_async().await;
        }
        let taken = lock(&self.0.state)
            .work
            .owned
            .as_ref()
            .filter(|work| work.stage.taken())
            .map(|work| {
                (
                    work.item.group.clone(),
                    work.item.name.clone(),
                    work.token.clone(),
                    pause_reason(&work.stage, ending),
                )
            });
        let Some((group, name, token, reason)) = taken else {
            return;
        };
        let pause = self
            .ledger()
            .work(WorkOp::Pause {
                work: name.clone(),
                token: token.clone(),
                stopped: true,
                reason: reason.into(),
            })
            .await;
        let mut state = lock(&self.0.state);
        if state.work.owns(&token) {
            state.work.owned = None;
        }
        let text = match pause {
            Ok(_) => {
                state
                    .work
                    .record(WorkReported::paused(group, name.clone(), reason));
                format!("Paused work {name}: {reason}. /groups to retry or cancel it")
            }
            Err(LedgerFailure::Refused { reason }) => reason,
            Err(LedgerFailure::Unavailable { reason } | LedgerFailure::Failed { reason }) => {
                format!(
                    "{PAUSE_UNCONFIRMED} {name}: {reason}; it returns to the queue once its lease lapses"
                )
            }
        };
        state.work.notify(text, false);
        self.0.host.changed.notify(usize::MAX);
    }

    /// Counts the pending work of this session's groups that its inbound
    /// policy passes over, by group and reason. Its own publications, which
    /// it never takes, do not count.
    pub async fn skipped_work(&self) -> Result<Vec<SkippedWork>, String> {
        let counting = {
            let state = lock(&self.0.state);
            state.ensure_open()?;
            state.ledger.work(WorkOp::Skipped {
                groups: state.groups.clone(),
                admission: state.admission(),
            })
        };
        picked(counting.await, |answer| match answer {
            WorkAnswer::Skipped { skipped } => Some(skipped),
            _ => None,
        })
    }

    /// Whether a notice since the last call asked the turn working on this session's work to
    /// stop. The notices stay for whoever shows them.
    pub fn take_stop(&self) -> bool {
        mem::take(&mut lock(&self.0.state).work.stop)
    }

    /// Whether guidance since the last call asked the turn working on this
    /// session's commission to stop its step, which only a `running` turn
    /// can. The turn it stops ends without holding this session's wakes, so
    /// the next turn reads the guidance.
    pub fn take_interrupt(&self, running: bool) -> bool {
        let mut state = lock(&self.0.state);
        let stops = mem::take(&mut state.work.interrupt) && running;
        state.work.interrupted |= stops;
        stops
    }

    /// Asks the turn working on this session's commission to stop its step,
    /// as admitted guidance that interrupts it does.
    #[cfg(all(test, unix))]
    pub(crate) fn interrupt_turn(&self) {
        lock(&self.0.state)
            .work
            .interrupt(super::INTERRUPTED_BY_GUIDANCE.into());
        self.0.host.changed.notify(usize::MAX);
    }

    /// Whether the runtime stopped this session's turn for guidance since
    /// the last call.
    pub fn take_interrupted(&self) -> bool {
        mem::take(&mut lock(&self.0.state).work.interrupted)
    }

    /// [`Self::request_pause`] for a cancellation that does not wait on it: a pause the
    /// history refuses or cannot confirm becomes a notice.
    pub fn pause_for_cancel(&self) {
        let pause = self.request_pause();
        let session = self.clone();
        smol::spawn(async move {
            if let Err(error) = pause.await {
                lock(&session.0.state).work.notify(error, false);
                session.0.host.changed.notify(usize::MAX);
            }
        })
        .detach();
    }

    pub fn take_work_notices(&self) -> Vec<WorkNotice> {
        lock(&self.0.state).work.log.notices.drain(..).collect()
    }

    /// What became of this session's group work since the last call, oldest
    /// first.
    pub fn take_work_reports(&self) -> Vec<WorkReported> {
        lock(&self.0.state).work.log.reports.drain(..).collect()
    }

    /// Follows what becomes of this session's group work from now on, for a reader other than
    /// the session's own tab, which still takes every notice and report itself.
    pub fn tap_work(&self) -> WorkTap {
        let tap = WorkTap::default();
        let taps = &mut lock(&self.0.state).work.taps;
        taps.retain(|tap| tap.strong_count() > 0);
        taps.push(Arc::downgrade(&tap.0));
        tap
    }

    /// The stamp of the latest change to any work item, where a cursor over
    /// this session's published work starts.
    pub async fn work_cursor(&self) -> Result<WorkCursor, String> {
        let cursor = self.ledger().work(WorkOp::Cursor).await;
        picked(cursor, |answer| match answer {
            WorkAnswer::Cursor { changed } => Some(WorkCursor(changed)),
            _ => None,
        })
    }

    /// Up to `limit` items that this session's publications queued and that
    /// changed after `after`, with their stamps, oldest change first. Two
    /// changes between calls show as the item's latest state.
    pub async fn published_work_since(
        &self,
        after: WorkCursor,
        limit: usize,
    ) -> Result<Vec<(WorkCursor, WorkItem)>, String> {
        let changed = self.ledger().work(WorkOp::Published {
            after: after.0,
            limit: u32::try_from(limit).unwrap_or(u32::MAX),
        });
        let items = picked(changed.await, items)?;
        Ok(items
            .into_iter()
            .map(|item| (WorkCursor(item.changed), item))
            .collect())
    }

    /// Every consumer group, for a person choosing what to join.
    pub async fn consumer_groups(&self) -> Result<Vec<WorkGroup>, String> {
        let groups = self.ledger().work(WorkOp::Groups).await;
        picked(groups, |answer| match answer {
            WorkAnswer::Groups { groups } => Some(groups),
            _ => None,
        })
    }

    /// Retries, pauses, or cancels the item `work` for this session's person,
    /// whichever member it was queued for.
    pub async fn manage_work(&self, work: &str, action: WorkAction) -> Result<ManagedWork, String> {
        let held = action == WorkAction::Pause;
        let managing = self.ledger().work(WorkOp::Manage {
            work: work.to_owned(),
            action,
        });
        let (item, repeats_claims) = picked(managing.await, |answer| match answer {
            WorkAnswer::Managed {
                item,
                repeats_claims,
            } => Some((*item, repeats_claims)),
            _ => None,
        })?;
        let mut state = lock(&self.0.state);
        state.work.polled = None;
        if held && let Some(reason) = &item.reason {
            state.work.record(WorkReported::paused(
                item.group.clone(),
                item.name.clone(),
                reason,
            ));
        }
        Ok(ManagedWork {
            item: AssignedWork::from(&item),
            repeats_claims,
        })
    }
}

impl PeerHost {
    /// Fails unless every group in `groups` exists in `space`, so a session
    /// never waits on a group nobody created.
    pub async fn check_groups(&self, groups: &[String], space: SpaceId) -> Result<(), String> {
        let checked = self.0.ledger()?.work(WorkOp::Check {
            space: (space != GENERAL).then_some(space),
            groups: groups.to_vec(),
        });
        picked(checked.await, |answer| {
            matches!(answer, WorkAnswer::Done).then_some(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{INVALID_GROUP, MAX_MEMBERSHIPS, TOO_MANY_MEMBERSHIPS, check_memberships};
    use test_case::test_case;

    const GROUP: &str = "ci-triage";
    const OTHER_GROUP: &str = "deploy-watch";
    const MALFORMED_GROUP: &str = "CI_Triage";

    #[test_case(&[GROUP, OTHER_GROUP], None; "distinct_groups")]
    #[test_case(&[GROUP, GROUP], Some(INVALID_GROUP); "duplicate")]
    #[test_case(&[MALFORMED_GROUP], Some(INVALID_GROUP); "malformed")]
    fn memberships_are_validated(groups: &[&str], error: Option<&str>) {
        let groups: Vec<String> = groups.iter().copied().map(str::to_owned).collect();
        assert_eq!(check_memberships(&groups).err().as_deref(), error);
    }

    #[test]
    fn memberships_are_bounded() {
        let groups: Vec<String> = (0..=MAX_MEMBERSHIPS)
            .map(|index| format!("{GROUP}-{index}"))
            .collect();
        assert!(check_memberships(&groups[..MAX_MEMBERSHIPS]).is_ok());
        assert_eq!(
            check_memberships(&groups).unwrap_err(),
            TOO_MANY_MEMBERSHIPS
        );
    }
}

#[cfg(all(test, unix))]
pub(crate) mod unix_tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;
    use std::time::Duration;

    use caudra_config::decisions::FeatureMode;
    use caudra_config::spaces::SpaceContext;
    use caudra_config::{InboundPolicy, MessagingConfig};
    use caudra_hooks::event::WorkOutcome as ReportedOutcome;
    use caudra_providers::{PeerAssignment, PeerAudience, PeerScreeningKind};
    use caudra_storage::StateDir;
    use caudra_storage::messages::{
        DEFAULT_MAX_ATTEMPTS, GroupPolicy, LEASE_MS, MAX_GROUPS, MAX_OUTSTANDING, MessageAudience,
        NewMessage, WorkItem, WorkOutcome, WorkRefusal, WorkState, Worker,
    };
    use caudra_storage::sessions::StoredPeerControls;
    use caudra_storage::spaces::GENERAL;
    use futures_lite::future;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        COMPLETION_REQUIRED, HELD_SCREENED_WORK, HELD_SCRIPT_WORK, HELD_UNSCREENED_WORK,
        MAX_MEMBERSHIPS, NOT_MEMBER, PAUSED_BY_CANCEL, SESSION_CLOSED, SkippedWork,
        TOO_MANY_MEMBERSHIPS, TURN_FAILED, TURN_LIMIT, WorkAction, WorkAnswer, WorkOp, WorkTap,
        check_memberships, picked,
    };
    use crate::decisions::Decisions;
    use crate::peers::hub::{
        HubHistory, MailRouter, MemoryMailStore, RouterOptions, attach_remote,
    };
    use crate::peers::mail::SenderNode;
    use crate::peers::screening::testing::{CLEAN, FLAGGED, Reply, screening, source};
    use crate::peers::script::tests::{script, script_hub, script_publish};
    use crate::peers::tests::{Recorder, configured_host, descriptor, directory, host, observe};
    use crate::peers::{HELD_SCREENED, RequestIdentity};
    use crate::peers::{
        PeerDescriptor, PeerHost, PeerSession, PolicyHold, PublishReceipt, SendFailure,
        SendFailureKind, SendOrigin, WorkCursor, WorkPause, WorkReported, lock, recipient_room,
        token, wall_ms,
    };
    use crate::{AgentMode, DoneReason};

    pub(crate) const GROUP: &str = "ci-triage";
    const OTHER_GROUP: &str = "deploy-watch";
    const MISSING_GROUP: &str = "no-such-group";
    const PATTERN: &str = "ci.*";
    const TOPIC: &str = "ci.failures";
    pub(crate) const TEXT: &str = "The nightly build failed";
    const REQUEST_ID: &str = "nightly-failure";
    const SUMMARY: &str = "Fixed the flaky linker step";
    const FAILURE: &str = "The runner ran out of disk";
    const LEASED: &str = "leased";
    const COMPLETED: &str = "completed";
    const LOST: &str = "Lost work";
    const RECOVERY: &str = "lease-recovery";
    const SCRIPT_LABEL: &str = "nightly-ci";
    const HOOK: &str = "nightly-digest";
    const PAGE: usize = 8;
    const SINGLE: usize = 1;
    const SINGLE_BACKLOG: u32 = 1;
    const BOTH_GROUPS: [&str; 2] = [GROUP, OTHER_GROUP];
    const STOPPED_ONCE: &str = "a lost item must ask once for the turn working on it to stop";
    const PAUSE_STALLED: &str = "a pause for a cancel must never wait on the history";
    const PAUSE_DEADLINE: Duration = Duration::from_secs(5);
    const TAPPED_ONCE: &str =
        "each reader of a session's work must see each outcome once, beside the session's own tab";
    const TAP_CHURN: usize = 64;
    const TAPS_KEPT: &str = "a session must let go of the work taps their readers let go of";
    const UNEXPECTED_STATE: &str = "screened work must be offered, parked, or left queued";
    const PARKED_ONCE: &str = "parked work must wait for its owner instead of being claimed again";
    const ENGINE_FAILED: Reply = Reply::Fail;
    const OFF: Option<FeatureMode> = Some(FeatureMode::Off);
    const SHADOW: Option<FeatureMode> = Some(FeatureMode::Shadow);
    const ADVISE: Option<FeatureMode> = Some(FeatureMode::Advise);
    const ENFORCE: Option<FeatureMode> = Some(FeatureMode::Enforce);
    const NOT_SCREENED: Option<PeerScreeningKind> = Some(PeerScreeningKind::NotScreened);
    const WOULD_FLAG: Option<PeerScreeningKind> = Some(PeerScreeningKind::WouldFlag);
    const FLAGGED_LABEL: Option<PeerScreeningKind> = Some(PeerScreeningKind::Flagged);
    const INCOMPLETE: Option<PeerScreeningKind> = Some(PeerScreeningKind::Incomplete);

    async fn grouped() -> (TempDir, PeerHost, PeerSession) {
        let directory = directory();
        let host = host(directory.path());
        let publisher = host
            .register(descriptor(directory.path(), InboundPolicy::Auto))
            .unwrap();
        create_group(&publisher, GROUP, GroupPolicy::default()).await;
        (directory, host, publisher)
    }

    async fn create_group(session: &PeerSession, name: &str, policy: GroupPolicy) {
        let name = name.to_owned();
        session
            .0
            .host
            .hub_history()
            .query(move |log| {
                log.create_group(&name, &[PATTERN.to_owned()], &policy, wall_ms())
                    .map(drop)
            })
            .await
            .unwrap();
    }

    fn member(host: &PeerHost, cwd: &Path, inbound: InboundPolicy) -> PeerSession {
        host.register_with_controls(
            descriptor(cwd, inbound),
            &MessagingConfig::default(),
            Some(StoredPeerControls {
                groups: vec![GROUP.into()],
                ..StoredPeerControls::default()
            }),
        )
        .unwrap()
    }

    async fn publish(publisher: &PeerSession) -> String {
        let audience = PeerAudience::Topic {
            topic: TOPIC.into(),
        };
        let receipt = publisher
            .publish(audience, TEXT, RequestIdentity::call(REQUEST_ID))
            .await
            .unwrap();
        receipt.queued[0].work.clone()
    }

    /// The hub's record of `work`, read through the session's own channel so
    /// it follows whatever the session's host sent before.
    async fn item(session: &PeerSession, work: &str) -> WorkItem {
        let read = session.ledger().work(WorkOp::Item {
            work: work.to_owned(),
        });
        picked(read.await, |answer| match answer {
            WorkAnswer::Item { item } => Some(*item),
            _ => None,
        })
        .unwrap()
    }

    /// Claims the oldest item and takes it into a turn, as a wake does.
    async fn start(worker: &PeerSession) {
        assert!(worker.acquire_work().await.unwrap());
        worker.claim_wake().unwrap().commit();
    }

    /// A member holding an item it took in and has not reported, for tests
    /// of the turn that holds it. The rest keeps the group alive.
    pub(crate) struct HeldWork {
        _directory: TempDir,
        _host: PeerHost,
        _publisher: PeerSession,
        pub(crate) worker: PeerSession,
        pub(crate) work: String,
    }

    impl HeldWork {
        /// Lets the item's lease lapse to another member, which the worker hears as it renews.
        pub(crate) async fn lose(&self) {
            let token = lock(&self.worker.0.state)
                .work
                .owned
                .as_ref()
                .unwrap()
                .token
                .clone();
            let lapsed = wall_ms() + 2 * LEASE_MS;
            let recovery = Worker {
                session: RECOVERY.into(),
                route: RECOVERY.into(),
                name: None,
                handle: None,
            };
            self.worker
                .0
                .host
                .hub_history()
                .query(move |log| log.claim_work(&recovery, &[], lapsed, |_| false))
                .await
                .unwrap();
            assert!(!self.worker.renew_work(&token).await);
        }
    }

    /// A peer host whose group [`GROUP`] takes what its publisher publishes, for a session
    /// that joins the group to work.
    pub(crate) struct WorkSource {
        directory: TempDir,
        pub(crate) host: Arc<PeerHost>,
        publisher: PeerSession,
    }

    impl WorkSource {
        pub(crate) async fn new() -> Self {
            let directory = directory();
            let host = Arc::new(host(directory.path()));
            let publisher = host
                .register(descriptor(directory.path(), InboundPolicy::Auto))
                .unwrap();
            create_group(&publisher, GROUP, GroupPolicy::default()).await;
            Self {
                directory,
                host,
                publisher,
            }
        }

        /// Registers another member of the group.
        pub(crate) fn member(&self) -> PeerSession {
            member(&self.host, self.directory.path(), InboundPolicy::Auto)
        }

        /// Registers another member that screens what it takes with `decisions`.
        pub(crate) fn screened_member(&self, decisions: &Decisions) -> PeerSession {
            screened_member(&self.host, self.directory.path(), decisions, &[])
        }

        /// Publishes [`TEXT`] for the group and names the item it queued.
        pub(crate) async fn publish(&self) -> String {
            publish(&self.publisher).await
        }
    }

    pub(crate) async fn held_work() -> HeldWork {
        let (directory, host, publisher) = grouped().await;
        let worker = member(&host, directory.path(), InboundPolicy::Auto);
        let work = publish(&publisher).await;
        start(&worker).await;
        HeldWork {
            _directory: directory,
            _host: host,
            _publisher: publisher,
            worker,
            work,
        }
    }

    #[test]
    fn claimed_work_wakes_one_turn_and_stays_owned_until_reported() {
        smol::block_on(async {
            let (directory, host, publisher) = grouped().await;
            let worker = member(&host, directory.path(), InboundPolicy::Auto);
            let work = publish(&publisher).await;
            assert!(!worker.has_pending());
            assert!(worker.acquire_work().await.unwrap());
            assert!(worker.has_pending());
            assert_eq!(worker.taken_work(), None);
            assert!(worker.claim().is_none());
            drop(worker.claim_wake().unwrap());
            let claim = worker.claim_wake().unwrap();
            let origin = claim.messages()[0].peer_event.clone().unwrap();
            assert_eq!(
                origin.assignment,
                Some(Box::new(PeerAssignment {
                    group: GROUP.into(),
                    work: work.clone(),
                    attempt: 1,
                    max_attempts: DEFAULT_MAX_ATTEMPTS,
                }))
            );
            claim.commit();
            assert!(!worker.has_pending());
            assert_eq!(worker.taken_work().as_ref(), Some(&work));
            assert!(!worker.acquire_work().await.unwrap());
            let owned = worker.owned_work().await.unwrap();
            assert_eq!(owned.len(), 1);
            assert_eq!(
                (owned[0].work.as_str(), owned[0].state.as_str()),
                (work.as_str(), LEASED)
            );
            let outcome = WorkOutcome::Completed(Some(SUMMARY.into()));
            let reported = worker.report_work(&work, outcome.clone()).await.unwrap();
            assert_eq!(
                (reported.state.as_str(), reported.result.as_deref()),
                (COMPLETED, Some(SUMMARY))
            );
            assert_eq!(worker.report_work(&work, outcome).await.unwrap(), reported);
            assert!(worker.owned_work().await.unwrap().is_empty());
            assert_eq!(worker.taken_work(), None);
        });
    }

    #[test_case(Some(DoneReason::EndTurn), COMPLETION_REQUIRED; "end_turn")]
    #[test_case(Some(DoneReason::MaxTokens), COMPLETION_REQUIRED; "max_tokens")]
    #[test_case(Some(DoneReason::MaxTurns), TURN_LIMIT; "turn_limit")]
    #[test_case(Some(DoneReason::Cancelled), PAUSED_BY_CANCEL; "cancelled")]
    #[test_case(None, TURN_FAILED; "failed")]
    fn turns_ending_without_an_outcome_pause_their_work(ending: Option<DoneReason>, reason: &str) {
        smol::block_on(async {
            let (directory, host, publisher) = grouped().await;
            let worker = member(&host, directory.path(), InboundPolicy::Auto);
            let work = publish(&publisher).await;
            start(&worker).await;
            worker.settle_work(ending).await;
            let paused = item(&publisher, &work).await;
            assert_eq!(
                (paused.state, paused.reason.as_deref()),
                (WorkState::Paused, Some(reason))
            );
            let notices = worker.take_work_notices();
            assert!(
                notices.len() == 1 && notices[0].text.contains(reason) && !notices[0].stop,
                "{notices:?}"
            );
            let other = member(&host, directory.path(), InboundPolicy::Auto);
            assert!(!other.acquire_work().await.unwrap());
            let reported = worker
                .report_work(&work, WorkOutcome::Completed(None))
                .await
                .unwrap();
            assert_eq!(reported.state, COMPLETED);
        });
    }

    #[test]
    fn cancelling_pauses_taken_work_and_returns_offered_work_to_the_queue() {
        smol::block_on(async {
            let (directory, host, publisher) = grouped().await;
            let worker = member(&host, directory.path(), InboundPolicy::Auto);
            let work = publish(&publisher).await;
            assert!(worker.acquire_work().await.unwrap());
            worker.request_pause().await.unwrap();
            let queued = item(&publisher, &work).await;
            assert_eq!((queued.state, queued.attempts), (WorkState::Pending, 0));
            start(&worker).await;
            worker.request_pause().await.unwrap();
            assert_eq!(item(&publisher, &work).await.state, WorkState::Pausing);
            let other = member(&host, directory.path(), InboundPolicy::Auto);
            assert!(!other.acquire_work().await.unwrap());
            worker.settle_work(Some(DoneReason::EndTurn)).await;
            let paused = item(&publisher, &work).await;
            assert_eq!(
                (paused.state, paused.reason.as_deref()),
                (WorkState::Paused, Some(PAUSED_BY_CANCEL))
            );
            assert!(!other.acquire_work().await.unwrap());
        });
    }

    /// A cancel goes out as soon as the pause is asked for, so the history has
    /// to hear the pause before anything the cancelled turn says next.
    #[test]
    fn a_pause_is_queued_before_it_is_awaited() {
        smol::block_on(async {
            let held = held_work().await;
            let pause = held.worker.request_pause();
            assert_eq!(
                item(&held.worker, &held.work).await.state,
                WorkState::Pausing
            );
            pause.await.unwrap();
        });
    }

    #[test]
    fn a_pause_on_another_machine_is_queued_before_it_is_awaited() {
        smol::block_on(async {
            let shared = SharedHub::new().await;
            let worker = shared.member(WORKING);
            let work = publish(&shared.publisher).await;
            start(&worker).await;
            let pause = worker.request_pause();
            assert_eq!(item(&worker, &work).await.state, WorkState::Pausing);
            pause.await.unwrap();
        });
    }

    #[test]
    fn a_pause_for_a_cancel_never_waits_on_the_history() {
        smol::block_on(async {
            let held = held_work().await;
            let history = held.worker.hold_history();
            let (paused, done) = flume::bounded(1);
            let watchdog = thread::spawn(move || {
                let stalled = done.recv_timeout(PAUSE_DEADLINE).is_err();
                drop(history);
                stalled
            });

            held.worker.pause_for_cancel();
            let _ = paused.send(());

            assert!(!watchdog.join().unwrap(), "{PAUSE_STALLED}");
            assert_eq!(
                item(&held.worker, &held.work).await.state,
                WorkState::Pausing
            );
        });
    }

    #[test_case(false, WorkState::Paused; "idle")]
    #[test_case(true, WorkState::Pausing; "busy")]
    fn closing_pauses_taken_work_for_the_closed_session(busy: bool, closed: WorkState) {
        smol::block_on(async {
            let (directory, host, publisher) = grouped().await;
            let worker = member(&host, directory.path(), InboundPolicy::Auto);
            let work = publish(&publisher).await;
            start(&worker).await;
            worker
                .update(PeerDescriptor {
                    busy,
                    ..worker.descriptor()
                })
                .unwrap();
            worker.close();
            let item_after_close = item(&publisher, &work).await;
            assert_eq!(
                (item_after_close.state, item_after_close.reason.as_deref()),
                (closed, Some(SESSION_CLOSED))
            );
            worker.settle_work(Some(DoneReason::Cancelled)).await;
            let paused = item(&publisher, &work).await;
            assert_eq!(
                (paused.state, paused.reason.as_deref()),
                (WorkState::Paused, Some(SESSION_CLOSED))
            );
        });
    }

    #[test_case(|worker: &PeerSession| worker.leave_group(GROUP).unwrap(); "left_the_group")]
    #[test_case(|worker: &PeerSession| worker.set_inbound(InboundPolicy::Hold).unwrap(); "held_by_policy")]
    #[test_case(PeerSession::suppress_wakes; "wakes_suppressed")]
    #[test_case(PeerSession::close; "closed")]
    fn offered_work_returns_to_the_queue_once_its_member_may_not_take_it(change: fn(&PeerSession)) {
        smol::block_on(async {
            let (directory, host, publisher) = grouped().await;
            let worker = member(&host, directory.path(), InboundPolicy::Auto);
            let work = publish(&publisher).await;
            assert!(worker.acquire_work().await.unwrap());
            change(&worker);
            assert!(!worker.has_pending());
            let other = member(&host, directory.path(), InboundPolicy::Auto);
            assert!(other.acquire_work().await.unwrap());
            assert_eq!(item(&publisher, &work).await.attempts, 1);
        });
    }

    #[test_case(InboundPolicy::Accept, true; "accept")]
    #[test_case(InboundPolicy::Auto, true; "auto")]
    #[test_case(InboundPolicy::Hold, false; "hold")]
    #[test_case(InboundPolicy::Refuse, false; "refuse")]
    fn members_take_only_work_their_inbound_policy_admits(inbound: InboundPolicy, takes: bool) {
        smol::block_on(async {
            let (directory, host, publisher) = grouped().await;
            let worker = member(&host, directory.path(), inbound);
            publish(&publisher).await;
            assert_eq!(worker.acquire_work().await.unwrap(), takes);
        });
    }

    #[test_case(InboundPolicy::Accept, &[]; "accept_skips_nothing")]
    #[test_case(InboundPolicy::Auto, &[(PolicyHold::Script, 1)]; "auto_skips_only_scripts")]
    #[test_case(InboundPolicy::Hold, &[(PolicyHold::Policy, 3)]; "hold_skips_all")]
    #[test_case(InboundPolicy::Refuse, &[(PolicyHold::Policy, 3)]; "refuse_skips_all")]
    fn skipped_work_counts_what_the_inbound_policy_passes_over(
        inbound: InboundPolicy,
        expected: &[(PolicyHold, u64)],
    ) {
        smol::block_on(async {
            let elsewhere = directory();
            let (directory, host, publisher) = grouped().await;
            let worker = member(&host, directory.path(), inbound);
            let outsider = host
                .register(descriptor(elsewhere.path(), InboundPolicy::Auto))
                .unwrap();
            for session in [&publisher, &outsider, &worker] {
                publish(session).await;
            }
            let hub = script_hub(directory.path(), &MessagingConfig::default());
            script(&hub, script_publish(SCRIPT_LABEL, TOPIC, TEXT))
                .await
                .unwrap();
            let skipped = worker.skipped_work().await.unwrap();
            let expected: Vec<SkippedWork> = expected
                .iter()
                .map(|(hold, count)| SkippedWork {
                    group: GROUP.into(),
                    hold: hold.clone(),
                    count: *count,
                })
                .collect();
            assert_eq!(skipped, expected);
        });
    }

    /// A member of [`GROUP`] that screens what it takes with `decisions`,
    /// and subscribes to `topics`.
    fn screened_member(
        host: &PeerHost,
        cwd: &Path,
        decisions: &Decisions,
        topics: &[&str],
    ) -> PeerSession {
        host.register_in(
            descriptor(cwd, InboundPolicy::Auto),
            &MessagingConfig::default(),
            Some(StoredPeerControls {
                groups: vec![GROUP.into()],
                topics: topics.iter().copied().map(str::to_owned).collect(),
                ..StoredPeerControls::default()
            }),
            None,
            Some(source(decisions)),
            SpaceContext::detached(),
        )
        .unwrap()
    }

    /// Who queued the work.
    #[derive(Clone, Copy, Debug)]
    enum Publisher {
        Session,
        Script,
    }

    /// What became of the work a member looked for.
    #[derive(Debug, PartialEq, Eq)]
    enum Taken {
        /// Offered to a turn under the screening label it carries.
        Offered(Option<PeerScreeningKind>),
        /// Paused for the owner, for the reason given.
        Parked(&'static str),
        /// Left in the queue.
        Skipped,
    }

    /// What became of `work`, which `worker` looked for.
    async fn taken(worker: &PeerSession, work: &str) -> Taken {
        if let Some(claim) = worker.claim_wake() {
            let origin = claim.messages()[0].peer_event.clone().unwrap();
            claim.commit();
            return Taken::Offered(origin.screening.map(|screening| screening.kind));
        }
        let item = item(worker, work).await;
        match item.state {
            WorkState::Pending => Taken::Skipped,
            WorkState::Paused => Taken::Parked(
                [HELD_SCREENED_WORK, HELD_UNSCREENED_WORK, HELD_SCRIPT_WORK]
                    .into_iter()
                    .find(|reason| item.reason.as_deref() == Some(reason))
                    .unwrap(),
            ),
            state => panic!("{UNEXPECTED_STATE}: {state:?}"),
        }
    }

    #[test_case(None, CLEAN, Publisher::Session, Taken::Offered(NOT_SCREENED); "no_engine_session")]
    #[test_case(OFF, FLAGGED, Publisher::Session, Taken::Offered(NOT_SCREENED); "off_session")]
    #[test_case(SHADOW, FLAGGED, Publisher::Session, Taken::Offered(WOULD_FLAG); "shadow_flagged_session")]
    #[test_case(ADVISE, CLEAN, Publisher::Session, Taken::Offered(None); "advise_clean_session")]
    #[test_case(ADVISE, FLAGGED, Publisher::Session, Taken::Offered(FLAGGED_LABEL); "advise_flagged_session")]
    #[test_case(ADVISE, ENGINE_FAILED, Publisher::Session, Taken::Offered(INCOMPLETE); "advise_failure_session")]
    #[test_case(ENFORCE, CLEAN, Publisher::Session, Taken::Offered(None); "enforce_clean_session")]
    #[test_case(ENFORCE, FLAGGED, Publisher::Session, Taken::Parked(HELD_SCREENED_WORK); "enforce_flagged_session")]
    #[test_case(ENFORCE, ENGINE_FAILED, Publisher::Session, Taken::Parked(HELD_UNSCREENED_WORK); "enforce_failure_session")]
    #[test_case(None, CLEAN, Publisher::Script, Taken::Skipped; "no_engine_script")]
    #[test_case(OFF, CLEAN, Publisher::Script, Taken::Skipped; "off_script")]
    #[test_case(ADVISE, CLEAN, Publisher::Script, Taken::Offered(None); "advise_clean_script")]
    #[test_case(ADVISE, FLAGGED, Publisher::Script, Taken::Parked(HELD_SCRIPT_WORK); "advise_flagged_script")]
    #[test_case(ENFORCE, CLEAN, Publisher::Script, Taken::Offered(None); "enforce_clean_script")]
    #[test_case(ENFORCE, FLAGGED, Publisher::Script, Taken::Parked(HELD_SCREENED_WORK); "enforce_flagged_script")]
    fn screening_decides_whether_a_member_takes_work(
        mode: Option<FeatureMode>,
        reply: Reply,
        publisher: Publisher,
        expected: Taken,
    ) {
        smol::block_on(async {
            let screens = mode.as_ref().is_some_and(|mode| *mode != FeatureMode::Off);
            let (directory, host, session) = grouped().await;
            let (decisions, calls) = screening(directory.path(), mode, reply);
            let worker = screened_member(&host, directory.path(), &decisions, &[]);
            let work = match publisher {
                Publisher::Session => publish(&session).await,
                Publisher::Script => {
                    let hub = script_hub(directory.path(), &MessagingConfig::default());
                    let receipt = script(&hub, script_publish(SCRIPT_LABEL, TOPIC, TEXT))
                        .await
                        .unwrap();
                    receipt.queued[0].work.clone()
                }
            };
            worker.acquire_work().await.unwrap();
            worker.screened().await;
            let found = taken(&worker, &work).await;
            assert_eq!(
                calls.load(Ordering::Acquire) > 0,
                screens && found != Taken::Skipped
            );
            if let Taken::Parked(reason) = expected {
                let notices = worker.take_work_notices();
                assert!(notices.iter().any(|notice| notice.text.contains(reason)));
                assert!(!worker.acquire_work().await.unwrap(), "{PARKED_ONCE}");
            }
            assert_eq!(found, expected);
        });
    }

    #[derive(Clone, Copy, Debug)]
    enum First {
        Mail,
        Work,
    }

    #[test_case(First::Mail; "mail_first")]
    #[test_case(First::Work; "work_first")]
    fn one_message_is_screened_once_as_mail_and_as_work(first: First) {
        smol::block_on(async {
            let (directory, host, publisher) = grouped().await;
            let (decisions, calls) = screening(directory.path(), ENFORCE, FLAGGED);
            let worker = screened_member(&host, directory.path(), &decisions, &[]);
            let subscribe = || screened_member(&host, directory.path(), &decisions, &[TOPIC]);
            let live = matches!(first, First::Mail).then(subscribe);
            let work = publish(&publisher).await;
            let subscriber = match live {
                Some(subscriber) => {
                    subscriber.screened().await;
                    worker.acquire_work().await.unwrap();
                    subscriber
                }
                None => {
                    worker.acquire_work().await.unwrap();
                    worker.screened().await;
                    let subscriber = subscribe();
                    subscriber.catch_up().await.unwrap();
                    subscriber
                }
            };
            subscriber.screened().await;
            worker.screened().await;
            assert_eq!(subscriber.held()[0].reason, HELD_SCREENED);
            assert_eq!(
                taken(&worker, &work).await,
                Taken::Parked(HELD_SCREENED_WORK)
            );
            assert_eq!(calls.load(Ordering::Acquire), 1);
        });
    }

    #[test_case(FLAGGED, HELD_SCREENED_WORK, PeerScreeningKind::Flagged; "flagged")]
    #[test_case(ENGINE_FAILED, HELD_UNSCREENED_WORK, PeerScreeningKind::Incomplete; "not_screened_in_full")]
    fn retrying_parked_work_releases_it_with_its_caution(
        reply: Reply,
        reason: &'static str,
        label: PeerScreeningKind,
    ) {
        smol::block_on(async {
            let (directory, host, publisher) = grouped().await;
            let (decisions, calls) = screening(directory.path(), ENFORCE, reply);
            let worker = screened_member(&host, directory.path(), &decisions, &[]);
            let work = publish(&publisher).await;
            worker.acquire_work().await.unwrap();
            worker.screened().await;
            assert_eq!(taken(&worker, &work).await, Taken::Parked(reason));
            let screened = calls.load(Ordering::Acquire);
            worker.manage_work(&work, WorkAction::Retry).await.unwrap();
            let other = screened_member(&host, directory.path(), &decisions, &[]);
            assert!(other.acquire_work().await.unwrap());
            other.screened().await;
            assert_eq!(taken(&other, &work).await, Taken::Offered(Some(label)));
            assert_eq!(calls.load(Ordering::Acquire), screened);
        });
    }

    #[test]
    fn people_manage_work_of_groups_that_exist() {
        smol::block_on(async {
            let (directory, host, publisher) = grouped().await;
            let worker = member(&host, directory.path(), InboundPolicy::Auto);
            host.check_groups(&[GROUP.into()], GENERAL).await.unwrap();
            let missing = host
                .check_groups(&[GROUP.into(), MISSING_GROUP.into()], GENERAL)
                .await
                .unwrap_err();
            assert!(missing.contains(MISSING_GROUP), "{missing}");
            let groups = worker.consumer_groups().await.unwrap();
            assert_eq!(
                groups
                    .iter()
                    .map(|group| group.name.as_str())
                    .collect::<Vec<_>>(),
                [GROUP]
            );
            let work = publish(&publisher).await;
            let paused = worker.manage_work(&work, WorkAction::Pause).await.unwrap();
            assert_eq!(paused.item.state, WorkState::Paused.as_str());
            assert!(!worker.acquire_work().await.unwrap());
            let retried = worker.manage_work(&work, WorkAction::Retry).await.unwrap();
            assert_eq!(retried.item.state, WorkState::Pending.as_str());
            let cancelled = worker.manage_work(&work, WorkAction::Cancel).await.unwrap();
            assert_eq!(cancelled.item.state, WorkState::Cancelled.as_str());
            assert!(worker.manage_work(&work, WorkAction::Pause).await.is_err());
            assert!(!worker.acquire_work().await.unwrap());
            assert_eq!(worker.leave_group(OTHER_GROUP).unwrap_err(), NOT_MEMBER);
        });
    }

    #[test_case(false; "held_before_any_claim")]
    #[test_case(true; "failed_after_a_claim")]
    fn retries_warn_only_of_claims_whose_effects_may_repeat(claimed: bool) {
        smol::block_on(async {
            let (directory, host, publisher) = grouped().await;
            let worker = member(&host, directory.path(), InboundPolicy::Auto);
            let work = publish(&publisher).await;
            if claimed {
                start(&worker).await;
                worker
                    .report_work(&work, WorkOutcome::Failed(FAILURE.into()))
                    .await
                    .unwrap();
            } else {
                worker.manage_work(&work, WorkAction::Pause).await.unwrap();
            }
            let retried = worker.manage_work(&work, WorkAction::Retry).await.unwrap();
            assert_eq!(
                (retried.item.state.as_str(), retried.repeats_claims),
                (WorkState::Pending.as_str(), claimed)
            );
        });
    }

    #[test]
    fn read_only_members_take_no_work_until_they_can_report() {
        smol::block_on(async {
            let (directory, host, publisher) = grouped().await;
            let worker = member(&host, directory.path(), InboundPolicy::Accept);
            let build = worker.descriptor();
            worker
                .update(PeerDescriptor {
                    mode: AgentMode::ReadOnly,
                    ..build.clone()
                })
                .unwrap();
            publish(&publisher).await;
            assert!(!worker.acquire_work().await.unwrap());
            worker.update(build).unwrap();
            assert!(worker.acquire_work().await.unwrap());
        });
    }

    #[test]
    fn publishers_never_take_their_own_work() {
        smol::block_on(async {
            let (directory, host, publisher) = grouped().await;
            publisher.join_group(GROUP).await.unwrap();
            publish(&publisher).await;
            assert!(!publisher.acquire_work().await.unwrap());
            let worker = member(&host, directory.path(), InboundPolicy::Auto);
            assert!(worker.acquire_work().await.unwrap());
        });
    }

    #[test]
    fn lost_leases_stop_the_turn_and_refuse_stale_reports() {
        smol::block_on(async {
            let (directory, host, publisher) = grouped().await;
            let worker = member(&host, directory.path(), InboundPolicy::Auto);
            let work = publish(&publisher).await;
            start(&worker).await;
            let token = lock(&worker.0.state)
                .work
                .owned
                .as_ref()
                .unwrap()
                .token
                .clone();
            assert!(worker.renew_work(&token).await);
            let lapsed = wall_ms() + 2 * LEASE_MS;
            let recovery = Worker {
                session: RECOVERY.into(),
                route: RECOVERY.into(),
                name: None,
                handle: None,
            };
            publisher
                .0
                .host
                .hub_history()
                .query(move |log| log.claim_work(&recovery, &[], lapsed, |_| false))
                .await
                .unwrap();
            assert_eq!(item(&publisher, &work).await.state, WorkState::Pending);
            assert!(!worker.renew_work(&token).await);
            let notices = worker.take_work_notices();
            assert!(
                notices.len() == 1 && notices[0].stop && notices[0].text.starts_with(LOST),
                "{notices:?}"
            );
            assert!(worker.take_stop() && !worker.take_stop(), "{STOPPED_ONCE}");
            assert!(
                worker
                    .report_work(&work, WorkOutcome::Completed(None))
                    .await
                    .is_err()
            );
            assert!(worker.owned_work().await.unwrap().is_empty());
        });
    }

    #[test]
    fn sessions_join_a_bounded_number_of_existing_groups() {
        smol::block_on(async {
            let (directory, host, publisher) = grouped().await;
            let worker = host
                .register(descriptor(directory.path(), InboundPolicy::Auto))
                .unwrap();
            let missing = worker.join_group(MISSING_GROUP).await.unwrap_err();
            assert!(missing.contains(MISSING_GROUP), "{missing}");
            let names: Vec<String> = (0..=MAX_MEMBERSHIPS)
                .map(|index| format!("{OTHER_GROUP}-{index}"))
                .collect();
            for name in &names {
                create_group(&publisher, name, GroupPolicy::default()).await;
            }
            for name in &names[..MAX_MEMBERSHIPS] {
                worker.join_group(name).await.unwrap();
            }
            assert_eq!(
                worker
                    .join_group(&names[MAX_MEMBERSHIPS])
                    .await
                    .unwrap_err(),
                TOO_MANY_MEMBERSHIPS
            );
            assert_eq!(worker.controls().groups, names[..MAX_MEMBERSHIPS]);
            assert_eq!(check_memberships(&names).unwrap_err(), TOO_MANY_MEMBERSHIPS);
            worker.leave_group(&names[0]).unwrap();
            worker.join_group(GROUP).await.unwrap();
            assert!(worker.groups().iter().any(|group| group == GROUP));
        });
    }

    fn topic() -> PeerAudience {
        PeerAudience::Topic {
            topic: TOPIC.into(),
        }
    }

    /// Publishes the `index`th of distinct messages as `origin` sends them.
    async fn publish_as(
        publisher: &PeerSession,
        origin: &SendOrigin,
        index: usize,
    ) -> Result<PublishReceipt, SendFailure> {
        let text = format!("{TEXT} {index}");
        let request_id = format!("{REQUEST_ID}-{index}");
        publisher
            .publish_from(
                origin,
                topic(),
                &text,
                None,
                false,
                RequestIdentity::call(&request_id),
            )
            .await
    }

    fn names(page: &[(WorkCursor, WorkItem)]) -> Vec<&str> {
        page.iter().map(|(_, item)| item.name.as_str()).collect()
    }

    #[test_case(InboundPolicy::Auto, false; "auto_same_workspace")]
    #[test_case(InboundPolicy::Auto, true; "auto_elsewhere")]
    #[test_case(InboundPolicy::Accept, true; "accept_elsewhere")]
    fn members_judge_marked_publications_as_their_session(inbound: InboundPolicy, elsewhere: bool) {
        smol::block_on(async {
            let other = directory();
            let (directory, host, publisher) = grouped().await;
            let cwd = if elsewhere {
                other.path()
            } else {
                directory.path()
            };
            let worker = member(&host, cwd, inbound);
            let hook = SendOrigin::Hook(HOOK.into());
            publish_as(&publisher, &hook, 0).await.unwrap();
            assert!(worker.acquire_work().await.unwrap());
            let claim = worker.claim_wake().unwrap();
            let origin = claim.messages()[0].peer_event.clone().unwrap();
            assert_eq!(origin.automation.as_deref(), Some(HOOK));
        });
    }

    #[test]
    fn group_work_never_reaches_the_observer() {
        smol::block_on(async {
            let (directory, host, publisher) = grouped().await;
            let worker = member(&host, directory.path(), InboundPolicy::Auto);
            let recorder = observe(&worker, Recorder::default());
            publish(&publisher).await;
            assert!(worker.acquire_work().await.unwrap());
            assert!(worker.claim_wake().is_some());
            assert!(recorder.seen().is_empty());
        });
    }

    #[test]
    fn published_work_pages_by_change_and_holds_only_this_sessions_items() {
        smol::block_on(async {
            let (directory, host, publisher) = grouped().await;
            let bystander = host
                .register(descriptor(directory.path(), InboundPolicy::Auto))
                .unwrap();
            let start = publisher.work_cursor().await.unwrap();
            let work = |receipt: PublishReceipt| receipt.queued[0].work.clone();
            let first = work(
                publish_as(&publisher, &SendOrigin::Session, 0)
                    .await
                    .unwrap(),
            );
            publish_as(&bystander, &SendOrigin::Session, 0)
                .await
                .unwrap();
            let second = work(
                publish_as(&publisher, &SendOrigin::Session, 1)
                    .await
                    .unwrap(),
            );
            let page = publisher.published_work_since(start, SINGLE).await.unwrap();
            assert_eq!(names(&page), [first.as_str()]);
            let rest = publisher
                .published_work_since(page[0].0, PAGE)
                .await
                .unwrap();
            assert_eq!(names(&rest), [second.as_str()]);
            let latest = rest[0].0;
            assert!(page[0].0 < latest);
            let none = publisher.published_work_since(latest, PAGE).await.unwrap();
            assert!(none.is_empty());
            let worker = member(&host, directory.path(), InboundPolicy::Auto);
            worker.claim_handle().unwrap();
            assert!(worker.acquire_work().await.unwrap());
            let changed = publisher.published_work_since(latest, PAGE).await.unwrap();
            assert_eq!(names(&changed), [first.as_str()]);
            let (cursor, item) = &changed[0];
            assert!(*cursor > latest);
            assert_eq!(publisher.work_cursor().await.unwrap(), *cursor);
            assert_eq!(
                (
                    item.group.as_str(),
                    &item.state,
                    item.attempts,
                    item.max_attempts
                ),
                (GROUP, &WorkState::Leased, 1, DEFAULT_MAX_ATTEMPTS)
            );
            assert_eq!(item.owner.as_ref().unwrap().handle, worker.handle());
            assert_eq!(
                item.message.message.audience,
                MessageAudience::Topic(TOPIC.into())
            );
        });
    }

    /// How the turn that took work in ends, or what a person does to it.
    enum Ending {
        Turn(Option<DoneReason>),
        Close,
        Person,
    }

    #[test_case(Ending::Turn(Some(DoneReason::EndTurn)), WorkPause::CompletionRequired; "completion_required")]
    #[test_case(Ending::Turn(Some(DoneReason::Cancelled)), WorkPause::Cancelled; "cancelled")]
    #[test_case(Ending::Turn(Some(DoneReason::MaxTurns)), WorkPause::TurnLimit; "turn_limit")]
    #[test_case(Ending::Turn(None), WorkPause::TurnFailed; "turn_failed")]
    #[test_case(Ending::Close, WorkPause::SessionClosed; "session_closed")]
    #[test_case(Ending::Person, WorkPause::Manual; "paused_by_a_person")]
    fn work_reports_name_the_pause_that_stopped_the_work(ending: Ending, pause: WorkPause) {
        smol::block_on(async {
            let (directory, host, publisher) = grouped().await;
            let worker = member(&host, directory.path(), InboundPolicy::Auto);
            let work = publish(&publisher).await;
            match ending {
                Ending::Turn(done) => {
                    start(&worker).await;
                    worker.settle_work(done).await;
                }
                Ending::Close => {
                    start(&worker).await;
                    worker.close();
                }
                Ending::Person => {
                    worker.manage_work(&work, WorkAction::Pause).await.unwrap();
                }
            }
            let paused = WorkReported {
                group: GROUP.into(),
                work,
                outcome: ReportedOutcome::Paused,
                pause: Some(pause),
                detail: None,
            };
            assert_eq!(worker.take_work_reports(), [paused]);
            assert!(worker.take_work_reports().is_empty());
        });
    }

    /// R-CPEER: every reader that taps a session's work sees each notice and report once, and
    /// the session's own tab still takes each one itself.
    #[test]
    fn every_tap_and_the_sessions_own_tab_see_each_work_outcome_once() {
        smol::block_on(async {
            let (directory, host, publisher) = grouped().await;
            let worker = member(&host, directory.path(), InboundPolicy::Auto);
            let taps = [worker.tap_work(), worker.tap_work()];
            publish(&publisher).await;
            start(&worker).await;
            worker.settle_work(Some(DoneReason::EndTurn)).await;

            let own = (worker.take_work_notices(), worker.take_work_reports());
            let tapped: Vec<_> = taps.iter().map(WorkTap::take).collect();
            let again: Vec<_> = taps.iter().map(WorkTap::take).collect();

            assert_eq!((own.0.len(), own.1.len()), (1, 1), "{TAPPED_ONCE}");
            assert_eq!(tapped, [own.clone(), own], "{TAPPED_ONCE}");
            assert!(
                again
                    .iter()
                    .all(|(notices, reports)| notices.is_empty() && reports.is_empty()),
                "{TAPPED_ONCE}"
            );
        });
    }

    /// R-CBOUNDS: links that attach and let go with no work between leave the session
    /// following only the readers still tapping it.
    #[test]
    fn taps_let_go_of_leave_nothing_behind() {
        let directory = directory();
        let host = host(directory.path());
        let worker = member(&host, directory.path(), InboundPolicy::Auto);
        for _ in 0..TAP_CHURN {
            drop(worker.tap_work());
        }

        let _kept = worker.tap_work();

        assert_eq!(lock(&worker.0.state).work.taps.len(), 1, "{TAPS_KEPT}");
    }

    #[test_case(WorkOutcome::Completed(Some(SUMMARY.into())), ReportedOutcome::Completed, SUMMARY; "completed")]
    #[test_case(WorkOutcome::Retry(FAILURE.into()), ReportedOutcome::Retry, FAILURE; "retried")]
    #[test_case(WorkOutcome::Failed(FAILURE.into()), ReportedOutcome::Failed, FAILURE; "failed")]
    fn work_reports_carry_the_outcome_the_agent_reported(
        outcome: WorkOutcome,
        reported: ReportedOutcome,
        detail: &str,
    ) {
        smol::block_on(async {
            let (directory, host, publisher) = grouped().await;
            let worker = member(&host, directory.path(), InboundPolicy::Auto);
            let work = publish(&publisher).await;
            start(&worker).await;
            worker.report_work(&work, outcome).await.unwrap();
            let expected = WorkReported {
                group: GROUP.into(),
                work,
                outcome: reported,
                pause: None,
                detail: Some(detail.into()),
            };
            assert_eq!(worker.take_work_reports(), [expected]);
        });
    }

    /// What leaves consumer groups no room for a publication.
    enum Full {
        Backlog,
        Outstanding,
        /// A retry after a group was added, which the hub counts again.
        Fanout,
        Destinations,
    }

    /// Queues work in `GROUP` and `MAX_GROUPS - 1` more groups until one more
    /// publication would exceed the outstanding limit.
    async fn fill_outstanding(publisher: &PeerSession) {
        for index in 1..MAX_GROUPS {
            let name = format!("{OTHER_GROUP}-{index}");
            create_group(publisher, &name, GroupPolicy::default()).await;
        }
        let sender = lock(&publisher.0.state)
            .sender(&publisher.0.route, &SendOrigin::Session)
            .history_entry();
        let messages: Vec<NewMessage> = (0..MAX_OUTSTANDING / MAX_GROUPS)
            .map(|_| NewMessage {
                message_id: token().unwrap(),
                audience: MessageAudience::Topic(TOPIC.into()),
                sender: sender.clone(),
                text: TEXT.into(),
                reply_to: None,
                created_ms: wall_ms(),
                thread: None,
            })
            .collect();
        publisher
            .0
            .host
            .hub_history()
            .query(move |log| {
                messages.iter().try_for_each(|message| {
                    log.record_publication(message, &[], usize::MAX).map(drop)
                })
            })
            .await
            .unwrap();
    }

    async fn group_full(full: Full) -> (SendFailure, String) {
        let directory = directory();
        let max_fanout = match full {
            Full::Fanout | Full::Destinations => SINGLE,
            Full::Backlog | Full::Outstanding => MessagingConfig::default().max_fanout,
        };
        let messaging = MessagingConfig {
            max_fanout,
            ..MessagingConfig::default()
        };
        let (_hub, host) = configured_host(directory.path(), &messaging);
        let publisher = host
            .register_with_controls(
                descriptor(directory.path(), InboundPolicy::Auto),
                &messaging,
                None,
            )
            .unwrap();
        let hook = SendOrigin::Hook(HOOK.into());
        let single_backlog = GroupPolicy {
            max_backlog: SINGLE_BACKLOG,
            ..GroupPolicy::default()
        };
        match full {
            Full::Backlog => {
                create_group(&publisher, GROUP, single_backlog).await;
                publish_as(&publisher, &hook, 0).await.unwrap();
                let failure = publish_as(&publisher, &hook, 1).await.unwrap_err();
                (failure, WorkRefusal::BacklogFull(GROUP.into()).to_string())
            }
            Full::Outstanding => {
                create_group(&publisher, GROUP, GroupPolicy::default()).await;
                fill_outstanding(&publisher).await;
                let failure = publish_as(&publisher, &hook, 0).await.unwrap_err();
                (failure, WorkRefusal::OutstandingFull.to_string())
            }
            Full::Fanout => {
                create_group(&publisher, GROUP, single_backlog).await;
                publish_as(&publisher, &hook, 0).await.unwrap();
                publish_as(&publisher, &hook, 1).await.unwrap_err();
                create_group(&publisher, OTHER_GROUP, GroupPolicy::default()).await;
                let failure = publish_as(&publisher, &hook, 1).await.unwrap_err();
                (
                    failure,
                    recipient_room(BOTH_GROUPS.len(), SINGLE).unwrap_err(),
                )
            }
            Full::Destinations => {
                for group in BOTH_GROUPS {
                    create_group(&publisher, group, GroupPolicy::default()).await;
                }
                let failure = publish_as(&publisher, &hook, 0).await.unwrap_err();
                (
                    failure,
                    recipient_room(BOTH_GROUPS.len(), SINGLE).unwrap_err(),
                )
            }
        }
    }

    #[test_case(Full::Backlog; "backlog_full")]
    #[test_case(Full::Outstanding; "outstanding_full")]
    #[test_case(Full::Fanout; "group_fanout")]
    #[test_case(Full::Destinations; "more_groups_than_destinations")]
    fn publications_consumer_groups_have_no_room_for_fail_as_group_full(full: Full) {
        let (failure, reason) = smol::block_on(group_full(full));
        assert_eq!(
            (failure.kind, failure.reason),
            (SendFailureKind::GroupFull, reason)
        );
    }

    const HUB_NODE: &str = "hub";
    const NODES: [&str; 2] = ["laptop", "desktop"];
    const PUBLISHING: usize = 0;
    const WORKING: usize = 1;
    const ONE_WINNER: &str = "exactly one of two competing workers must claim the one item";
    const LATE_REPORT: &str = "a completion past the hub's lease must be refused";
    const RETRY_KEPT: &str = "the member that retried the work must own its outcome";
    const SAME_HISTORY: &str = "every machine must read the hub's one history";

    /// Two instances on machines of their own, linked to one hub whose clock
    /// only the test turns.
    struct SharedHub {
        hub_directory: TempDir,
        clock: Arc<AtomicU64>,
        hub: MailRouter<MemoryMailStore>,
        publisher: PeerSession,
        hosts: [PeerHost; 2],
        directories: [TempDir; 2],
    }

    impl SharedHub {
        async fn new() -> Self {
            let hub_directory = directory();
            let directories = [directory(), directory()];
            let clock = Arc::new(AtomicU64::new(wall_ms()));
            let hosts = [PUBLISHING, WORKING].map(|machine| {
                PeerHost::unlinked_in(directories[machine].path().to_owned(), Arc::default())
                    .unwrap()
            });
            let hub = Self::router(hub_directory.path(), &clock);
            for machine in [PUBLISHING, WORKING] {
                attach_remote(&hub, &hosts[machine], Self::node(machine)).unwrap();
            }
            let publisher = hosts[PUBLISHING]
                .register(descriptor(
                    directories[PUBLISHING].path(),
                    InboundPolicy::Auto,
                ))
                .unwrap();
            create_group(&publisher, GROUP, GroupPolicy::default()).await;
            Self {
                hub_directory,
                clock,
                hub,
                publisher,
                hosts,
                directories,
            }
        }

        fn node(machine: usize) -> SenderNode {
            SenderNode {
                id: NODES[machine].into(),
                label: NODES[machine].into(),
            }
        }

        fn router(directory: &Path, clock: &Arc<AtomicU64>) -> MailRouter<MemoryMailStore> {
            let now = Arc::clone(clock);
            let state = StateDir::from_path(directory.to_owned());
            MailRouter::with_history(
                MemoryMailStore::default(),
                SenderNode {
                    id: HUB_NODE.into(),
                    label: HUB_NODE.into(),
                },
                RouterOptions {
                    clock: Arc::new(move || now.load(Ordering::Relaxed)),
                    ..RouterOptions::default()
                },
                HubHistory::open(&state, &MessagingConfig::default()).unwrap(),
            )
        }

        /// A member of [`GROUP`] on `machine` that takes work from any machine.
        fn member(&self, machine: usize) -> PeerSession {
            member(
                &self.hosts[machine],
                self.directories[machine].path(),
                InboundPolicy::Accept,
            )
        }

        fn advance(&self, by: u64) {
            self.clock.fetch_add(by, Ordering::Relaxed);
        }

        /// Cuts `machine` off the hub.
        fn partition(&self, machine: usize) {
            lock(&self.hosts[machine].0.mail).take();
        }

        fn relink(&self, machine: usize) {
            attach_remote(&self.hub, &self.hosts[machine], Self::node(machine)).unwrap();
        }

        /// Starts the hub again on the history it kept, as a restarted
        /// `caudra serve` does, and both machines link to it again.
        fn restart(&mut self) {
            self.hub = Self::router(self.hub_directory.path(), &self.clock);
            for machine in [PUBLISHING, WORKING] {
                self.relink(machine);
            }
        }
    }

    fn token_of(worker: &PeerSession) -> String {
        lock(&worker.0.state)
            .work
            .owned
            .as_ref()
            .unwrap()
            .token
            .clone()
    }

    fn lost_once(worker: &PeerSession) {
        let notices = worker.take_work_notices();
        assert!(
            notices.len() == 1 && notices[0].stop && notices[0].text.starts_with(LOST),
            "{notices:?}"
        );
        assert!(worker.take_stop() && !worker.take_stop(), "{STOPPED_ONCE}");
    }

    #[test]
    fn a_member_on_another_machine_takes_and_completes_published_work() {
        smol::block_on(async {
            let shared = SharedHub::new().await;
            let worker = shared.member(WORKING);
            let work = publish(&shared.publisher).await;
            start(&worker).await;
            worker
                .report_work(&work, WorkOutcome::Completed(Some(SUMMARY.into())))
                .await
                .unwrap();
            let done = item(&shared.publisher, &work).await;
            assert_eq!(
                (
                    done.state,
                    done.result.as_deref(),
                    done.attempts,
                    done.owner.map(|owner| owner.session)
                ),
                (
                    WorkState::Completed,
                    Some(SUMMARY),
                    1,
                    Some(worker.session_id().to_string())
                )
            );
        });
    }

    #[test]
    fn competing_workers_on_two_machines_claim_one_item_once() {
        smol::block_on(async {
            let shared = SharedHub::new().await;
            let near = shared.member(PUBLISHING);
            let far = shared.member(WORKING);
            publish(&shared.publisher).await;
            let (near_claimed, far_claimed) =
                future::zip(near.acquire_work(), far.acquire_work()).await;
            assert!(near_claimed.unwrap() ^ far_claimed.unwrap(), "{ONE_WINNER}");
        });
    }

    #[test]
    fn a_completion_after_a_partition_longer_than_the_lease_loses_to_the_retry() {
        smol::block_on(async {
            let shared = SharedHub::new().await;
            let partitioned = shared.member(PUBLISHING);
            let work = publish(&shared.publisher).await;
            start(&partitioned).await;
            let token = token_of(&partitioned);
            shared.partition(PUBLISHING);
            assert!(partitioned.renew_work(&token).await);
            shared.advance(2 * LEASE_MS);
            let retrying = shared.member(WORKING);
            start(&retrying).await;
            shared.relink(PUBLISHING);
            assert!(!partitioned.renew_work(&token).await);
            lost_once(&partitioned);
            assert!(
                partitioned
                    .report_work(&work, WorkOutcome::Completed(None))
                    .await
                    .is_err(),
                "{LATE_REPORT}"
            );
            retrying
                .report_work(&work, WorkOutcome::Completed(Some(SUMMARY.into())))
                .await
                .unwrap();
            let done = item(&retrying, &work).await;
            assert_eq!(
                (
                    done.state,
                    done.result.as_deref(),
                    done.attempts,
                    done.owner.map(|owner| owner.session)
                ),
                (
                    WorkState::Completed,
                    Some(SUMMARY),
                    2,
                    Some(retrying.session_id().to_string())
                ),
                "{RETRY_KEPT}"
            );
        });
    }

    #[test]
    fn a_lease_outlives_a_hub_restart() {
        smol::block_on(async {
            let mut shared = SharedHub::new().await;
            let worker = shared.member(WORKING);
            let work = publish(&shared.publisher).await;
            start(&worker).await;
            let token = token_of(&worker);
            shared.restart();
            shared.advance(LEASE_MS / 2);
            assert!(worker.renew_work(&token).await);
            shared.advance(LEASE_MS * 3 / 4);
            assert!(!shared.member(PUBLISHING).acquire_work().await.unwrap());
            let done = worker
                .report_work(&work, WorkOutcome::Completed(Some(SUMMARY.into())))
                .await
                .unwrap();
            assert_eq!(done.state, COMPLETED);
        });
    }

    #[derive(Debug, Clone, Copy)]
    enum Stale {
        Renew,
        Finish,
    }

    #[test_case(Stale::Renew; "renew")]
    #[test_case(Stale::Finish; "finish")]
    fn a_lapsed_lease_refuses_its_worker_before_any_sweep(stale: Stale) {
        smol::block_on(async {
            let shared = SharedHub::new().await;
            let worker = shared.member(WORKING);
            let work = publish(&shared.publisher).await;
            start(&worker).await;
            let token = token_of(&worker);
            shared.advance(2 * LEASE_MS);
            match stale {
                Stale::Renew => {
                    assert!(!worker.renew_work(&token).await);
                    lost_once(&worker);
                }
                Stale::Finish => assert!(
                    worker
                        .report_work(&work, WorkOutcome::Completed(None))
                        .await
                        .is_err(),
                    "{LATE_REPORT}"
                ),
            }
            let retrying = shared.member(PUBLISHING);
            assert!(retrying.acquire_work().await.unwrap());
            assert_eq!(item(&retrying, &work).await.attempts, 2);
        });
    }

    #[test]
    fn both_machines_read_one_history_with_its_provenance() {
        smol::block_on(async {
            let shared = SharedHub::new().await;
            let readers = [shared.member(PUBLISHING), shared.member(WORKING)];
            let work = publish(&shared.publisher).await;
            let mut pages = Vec::new();
            for reader in &readers {
                pages.push(
                    reader
                        .read_history(Some(TOPIC.into()), None, PAGE)
                        .await
                        .unwrap(),
                );
            }
            assert_eq!(pages[0], pages[1], "{SAME_HISTORY}");
            assert_eq!(pages[0].messages.len(), 1);
            let sender = item(&readers[WORKING], &work).await.message.message.sender;
            assert_eq!(
                (sender.node.as_deref(), sender.node_label.as_deref()),
                (Some(NODES[PUBLISHING]), Some(NODES[PUBLISHING]))
            );
        });
    }
}
