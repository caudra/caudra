use std::collections::{HashMap, HashSet};
use std::mem;
use std::sync::Arc;

use caudra_storage::agents::{ConversationBinding, Lifecycle, Resolution, Revision};
use caudra_storage::id::AgentId;
use caudra_storage::mail::QueuedMail;
use tracing::warn;

use super::{
    AgentPin, DRAIN_RETRY_DELAY, MailFuture, MailRouter, MailStore, MailTask, Router, RouterState,
    SenderNode, agent_pin, lock,
};
use crate::peers::Delivery;

const MAX_CONCURRENT_WAKES: usize = 8;
const MAX_WAKE_BACKOFF_MULTIPLIER: u32 = 32;
const WAKE_TIMEOUT: &str = "The agent host did not finish its wake request in time";
pub const LIMITS_UNREAD: &str =
    "The hub could not read the agent's limits; its mail waits until it can";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WakeRequest {
    Started,
    /// Nothing started, and the hub asks again later.
    Deferred {
        reason: String,
    },
    /// The host went silent, so the agent may have started. The hub asks
    /// again later.
    Unanswered {
        reason: String,
    },
    Refused {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeSender {
    pub route: String,
    pub node: Option<SenderNode>,
    pub external: bool,
    pub ingress_token: Option<String>,
}

/// The host must recheck revision, lifecycle and conversation generation
/// before opening ACP on the pinned node. `Started` does not admit mail.
pub trait WakeHost: Send + Sync {
    fn wake<'a>(
        &'a self,
        agent: &'a AgentId,
        revision: &'a Revision,
        conversation: Option<&'a ConversationBinding>,
        sender: &'a WakeSender,
    ) -> MailFuture<'a, WakeRequest>;
    /// Whether a process that could open an agent pinned to `node` is linked
    /// now. The directory and the setup check ask it, never a wake.
    fn reaches(&self, node: &str) -> bool {
        let _ = node;
        false
    }
}

/// Where the hub asks [`WakeAdmission`] about mail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// A sender hands the hub mail.
    Send,
    /// The hub would wake the recipient for queued mail.
    Wake,
    /// The hub would offer queued mail to the recipient's live session.
    Drain,
}

#[derive(Debug, Clone, Copy)]
pub struct AdmissionRequest<'a> {
    pub stage: Stage,
    /// The agent the mail is for, when it is one.
    pub recipient: Option<&'a AgentId>,
    pub chain: Option<&'a str>,
    pub now_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdmissionRefusal {
    /// A limit holds the mail back; it stays queued, the reason shown.
    Limit(String),
    /// The chain spent its budget: the hub stops it and dead-letters its mail.
    ChainSpent(String),
    /// What decides about the mail could not be read. It stays queued and is
    /// offered again.
    Store(String),
}

impl AdmissionRefusal {
    pub(super) fn reason(&self) -> &str {
        match self {
            Self::Limit(reason) | Self::ChainSpent(reason) => reason,
            Self::Store(_) => LIMITS_UNREAD,
        }
    }
}

/// Budget and chain checks before mail spends anything. The router asks
/// under its lock, so a check reads the store and nothing slower.
pub trait WakeAdmission: Send + Sync {
    fn admit(
        &self,
        store: &mut dyn MailStore,
        request: &AdmissionRequest<'_>,
    ) -> Result<(), AdmissionRefusal>;
    /// Whether the space of `agent` lets it take mail now. The router asks it
    /// once for all the mail that waits, and [`Self::admit`] for each message.
    fn check_home(
        &self,
        store: &mut dyn MailStore,
        agent: &AgentId,
    ) -> Result<(), AdmissionRefusal>;
    /// Why no session may run on the machine `node` now, for mail to one there
    /// that no agent holds.
    fn blocked(&self, node: &str) -> Option<String> {
        let _ = node;
        None
    }
    /// A wake [`Self::admit`] let start has finished. One that was `put_off`
    /// started nothing and does not count.
    fn finished(&self, agent: &AgentId, put_off: bool) {
        let _ = (agent, put_off);
    }
}

#[derive(Default)]
pub(super) struct Wakes {
    host: Option<Arc<dyn WakeHost>>,
    admission: Option<Arc<dyn WakeAdmission>>,
    reservations: HashMap<AgentId, Reservation>,
    /// The agents to offer their mail again soon: what decides about it could
    /// not be read, or a drain from before the last offer still ran.
    again: HashSet<AgentId>,
}

struct Reservation {
    running: bool,
    retry_after_ms: u64,
    attempts: u32,
}

impl Wakes {
    pub(super) fn host(&self) -> Option<&Arc<dyn WakeHost>> {
        self.host.as_ref()
    }

    /// Drops `agent`'s reservation unless a wake of it runs now.
    fn forget_backoff(&mut self, agent: &AgentId) {
        if self
            .reservations
            .get(agent)
            .is_some_and(|reservation| !reservation.running)
        {
            self.reservations.remove(agent);
        }
    }

    fn finished(&self, agent: &AgentId, put_off: bool) {
        if let Some(admission) = &self.admission {
            admission.finished(agent, put_off);
        }
    }
}

impl<S: MailStore> RouterState<S> {
    /// Asks the installed admission about `row` of `chain` for `recipient`
    /// at `stage`. A refusal is shown on the row, and a spent chain stops and
    /// dead-letters its mail.
    pub(super) fn admit_budget(
        &mut self,
        stage: Stage,
        recipient: &AgentId,
        row: i64,
        chain: Option<&str>,
        now_ms: u64,
    ) -> Result<(), AdmissionRefusal> {
        let refusal = match self.admission(stage, Some(recipient), chain, now_ms) {
            Ok(()) => return Ok(()),
            Err(refusal) => refusal,
        };
        match (&refusal, chain) {
            (AdmissionRefusal::ChainSpent(reason), Some(chain)) => {
                self.exhaust_chain(chain, reason, now_ms);
            }
            _ => self.hold(recipient, [row], &refusal),
        }
        Err(refusal)
    }

    /// Shows on `rows`, mail for `agent`, why they wait.
    fn hold(
        &mut self,
        agent: &AgentId,
        rows: impl IntoIterator<Item = i64>,
        refusal: &AdmissionRefusal,
    ) {
        if let AdmissionRefusal::Store(error) = refusal {
            warn!(%error, %agent, "mail admission not read");
            self.wakes.again.insert(*agent);
        }
        for row in rows {
            let _ = self.store.note_problem(row, refusal.reason());
        }
    }

    /// Whether the space of `agent` lets it take mail now. While it does not,
    /// the `queued` mail shows why.
    pub(super) fn home_takes_mail(&mut self, agent: &AgentId, queued: &[QueuedMail]) -> bool {
        let Err(refusal) = self.check_home(agent) else {
            return true;
        };
        let news = (queued.iter())
            .filter(|row| row.problem.as_deref() != Some(refusal.reason()))
            .map(|row| row.id);
        self.hold(agent, news, &refusal);
        false
    }

    pub(super) fn check_home(&mut self, agent: &AgentId) -> Result<(), AdmissionRefusal> {
        match self.wakes.admission.clone() {
            Some(admission) => admission.check_home(&mut self.store, agent),
            None => Ok(()),
        }
    }

    /// Why the machine of `endpoint` may run no session now.
    pub(super) fn blocked(&self, endpoint: u64) -> Option<String> {
        let machine = &self.endpoints.get(&endpoint)?.node.id;
        self.wakes.admission.as_ref()?.blocked(machine)
    }

    pub(super) fn admission(
        &mut self,
        stage: Stage,
        recipient: Option<&AgentId>,
        chain: Option<&str>,
        now_ms: u64,
    ) -> Result<(), AdmissionRefusal> {
        let Some(admission) = self.wakes.admission.clone() else {
            return Ok(());
        };
        admission.admit(
            &mut self.store,
            &AdmissionRequest {
                stage,
                recipient,
                chain,
                now_ms,
            },
        )
    }

    /// Stops `chain` for `reason` and dead-letters the mail of it that no
    /// receiver took.
    pub(super) fn exhaust_chain(&mut self, chain: &str, reason: &str, now_ms: u64) {
        if let Err(error) = self.store.stop_chain(chain, reason) {
            warn!(%error, chain, "spent chain not stopped");
        }
        match self.store.dead_letter_chain(chain, reason, now_ms) {
            Ok(rows) => {
                if !rows.is_empty() {
                    self.deadlines.notify(usize::MAX);
                }
                for row in rows {
                    self.waiters.remove(&row);
                    self.offered.remove(&row);
                }
            }
            Err(error) => warn!(%error, chain, "spent chain's mail not dead-lettered"),
        }
    }
}

impl<S: MailStore> MailRouter<S> {
    /// With no host, mail remains queued. Install before accepting mail.
    pub fn set_wake_host(
        &self,
        host: Arc<dyn WakeHost>,
        admission: Option<Arc<dyn WakeAdmission>>,
    ) {
        let mut state = lock(&self.0.state);
        state.wakes.host = Some(host);
        state.wakes.admission = admission;
    }

    /// Offers the mail queued for `agent` under `alias` again, waking the
    /// agent when nothing holds it, as once its owner resumed it, without
    /// waiting out an earlier wake's backoff. `None` when `alias` does not
    /// reach `agent` or a drain runs already.
    pub fn wake(&self, alias: &str, agent: &AgentId) -> Option<MailTask> {
        let pin = {
            let mut state = lock(&self.0.state);
            let Ok(Resolution::Agent { agent, binding }) = state.store.resolve(alias, Some(agent))
            else {
                return None;
            };
            state.wakes.forget_backoff(&agent.id);
            if !state.draining.insert(agent.id) {
                return None;
            }
            agent_pin(agent, binding)
        };
        Some(Arc::clone(&self.0).drain(pin))
    }

    /// Offers the mail queued for the agents pinned to `node` again, as once a
    /// process of that node linked. `None` when no mail waits.
    pub fn wake_node(&self, node: &str) -> Option<MailTask> {
        self.offer(|pin| pin.node == node)
            .inspect_err(|error| warn!(%error, node, "mail waiting for the node unread"))
            .ok()?
    }

    /// Offers the mail queued for every agent again, as once what held it may
    /// be over. `None` when no mail waits.
    pub fn offer_waiting(&self) -> Result<Option<MailTask>, String> {
        self.offer(|_| true)
    }

    /// Offers mail again to the agents whose limits could not be read, and to
    /// those an earlier offer left out because their drain still ran. `None`
    /// when there are none.
    pub fn offer_again(&self) -> Result<Option<MailTask>, String> {
        let agents = mem::take(&mut lock(&self.0.state).wakes.again);
        if agents.is_empty() {
            return Ok(None);
        }
        self.offer(|pin| agents.contains(&pin.agent))
            .inspect_err(|_| lock(&self.0.state).wakes.again.extend(&agents))
    }

    /// Offers the mail queued for the agents `wanted` picks again, waking each
    /// that nothing holds without waiting out an earlier wake's backoff.
    fn offer(&self, wanted: impl Fn(&AgentPin) -> bool) -> Result<Option<MailTask>, String> {
        let pins = {
            let mut state = lock(&self.0.state);
            let waiting = state.store.waiting()?;
            waiting
                .into_iter()
                .filter(wanted)
                .filter(|pin| {
                    state.wakes.forget_backoff(&pin.agent);
                    let drains = state.draining.insert(pin.agent);
                    if !drains {
                        state.wakes.again.insert(pin.agent);
                    }
                    drains
                })
                .collect()
        };
        Ok(self.drains(pins))
    }
}

impl<S: MailStore> Router<S> {
    pub(super) async fn request_wake(&self, pin: &AgentPin) -> bool {
        let request = {
            let mut state = lock(&self.state);
            let Some(host) = state.wakes.host.clone() else {
                return false;
            };
            if state.paused {
                return false;
            }
            if state.holder(pin).is_some() {
                // Held, so the last wake worked: the next starts without backoff.
                state.wakes.forget_backoff(&pin.agent);
                return false;
            }
            let now = (self.options.clock)();
            if state
                .wakes
                .reservations
                .get(&pin.agent)
                .is_some_and(|reservation| reservation.running || reservation.retry_after_ms > now)
                || state
                    .wakes
                    .reservations
                    .values()
                    .filter(|reservation| reservation.running)
                    .count()
                    >= MAX_CONCURRENT_WAKES
            {
                return true;
            }
            let Ok(Some(agent)) = state.store.agent(&pin.agent) else {
                return false;
            };
            if !agent.persistent || agent.lifecycle != Lifecycle::Active {
                return false;
            }
            let Ok(Some(revision)) = state.store.revision(&pin.agent) else {
                return false;
            };
            if !revision.definition.enabled {
                return false;
            }
            let Ok(conversation) = state.store.conversation(&pin.agent) else {
                return false;
            };
            let Ok(rows) = state.store.queued(&pin.agent) else {
                return false;
            };
            if !state.home_takes_mail(&pin.agent, &rows) {
                return false;
            }
            let mut admitted = None;
            for row in rows {
                let chain = row.mail.chain.as_ref().map(|chain| chain.chain_id.as_str());
                if row.mail.expires_ms <= now
                    || chain.is_some_and(|chain| !matches!(state.store.stopped(chain), Ok(None)))
                {
                    continue;
                }
                if state
                    .admit_budget(Stage::Wake, &pin.agent, row.id, chain, now)
                    .is_ok()
                {
                    admitted = Some(row);
                    break;
                }
            }
            let Some(row) = admitted else {
                return false;
            };
            let Ok(delivery) = serde_json::from_str::<Delivery>(&row.mail.delivery) else {
                state.wakes.finished(&pin.agent, true);
                return false;
            };
            let sender = WakeSender {
                route: delivery.sender.route.target(),
                node: delivery.sender.node,
                external: delivery.sender.external,
                ingress_token: delivery.sender.ingress_token,
            };
            let attempts = state
                .wakes
                .reservations
                .get(&pin.agent)
                .map_or(1, |reservation| reservation.attempts.saturating_add(1));
            state.wakes.reservations.insert(
                pin.agent,
                Reservation {
                    running: true,
                    retry_after_ms: now,
                    attempts,
                },
            );
            (host, revision, conversation, sender, row.id)
        };
        let (host, revision, conversation, sender, row) = request;
        let result = self
            .within(async {
                Some(
                    host.wake(&pin.agent, &revision, conversation.as_ref(), &sender)
                        .await,
                )
            })
            .await
            .unwrap_or_else(|| WakeRequest::Unanswered {
                reason: WAKE_TIMEOUT.into(),
            });
        let mut state = lock(&self.state);
        let put_off = matches!(result, WakeRequest::Deferred { .. });
        state.wakes.finished(&pin.agent, put_off);
        if let Some(reservation) = state.wakes.reservations.get_mut(&pin.agent) {
            reservation.running = false;
            let multiplier = 1_u32
                .checked_shl(reservation.attempts.saturating_sub(1))
                .unwrap_or(MAX_WAKE_BACKOFF_MULTIPLIER)
                .min(MAX_WAKE_BACKOFF_MULTIPLIER);
            reservation.retry_after_ms = (self.options.clock)()
                .saturating_add(DRAIN_RETRY_DELAY.as_millis() as u64 * u64::from(multiplier));
        }
        if let WakeRequest::Deferred { reason }
        | WakeRequest::Unanswered { reason }
        | WakeRequest::Refused { reason } = &result
        {
            let _ = state.store.note_problem(row, reason);
        }
        !matches!(result, WakeRequest::Refused { .. })
    }
}
