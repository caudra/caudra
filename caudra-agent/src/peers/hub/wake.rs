use std::collections::HashMap;
use std::sync::Arc;

use caudra_storage::agents::{ConversationBinding, Lifecycle, Resolution, Revision};
use caudra_storage::id::AgentId;

use super::{
    AgentPin, DRAIN_RETRY_DELAY, MailFuture, MailRouter, MailStore, MailTask, Router, SenderNode,
    agent_pin, lock,
};
use crate::peers::Delivery;

const MAX_CONCURRENT_WAKES: usize = 8;
const MAX_WAKE_BACKOFF_MULTIPLIER: u32 = 32;
const WAKE_TIMEOUT: &str = "The agent host did not finish its wake request in time";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WakeRequest {
    Started,
    Deferred { reason: String },
    Refused { reason: String },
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
}

/// Phase 4 supplies budget and chain checks before a wake spends resources.
pub trait WakeAdmission: Send + Sync {
    fn admit(
        &self,
        recipient: &AgentId,
        sender: &WakeSender,
        chain: Option<&str>,
    ) -> Result<(), String>;
}

#[derive(Default)]
pub(super) struct Wakes {
    host: Option<Arc<dyn WakeHost>>,
    admission: Option<Arc<dyn WakeAdmission>>,
    reservations: HashMap<AgentId, Reservation>,
}

struct Reservation {
    running: bool,
    retry_after_ms: u64,
    attempts: u32,
}

impl Wakes {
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
}

impl<S: MailStore> Router<S> {
    pub(super) async fn request_wake(&self, pin: &AgentPin) -> bool {
        let request = {
            let mut state = lock(&self.state);
            let Some(host) = state.wakes.host.clone() else {
                return false;
            };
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
            let Some(row) = rows.into_iter().find(|row| {
                row.mail.expires_ms > now
                    && row.mail.chain.as_ref().is_none_or(|chain| {
                        state
                            .store
                            .stopped(&chain.chain_id)
                            .is_ok_and(|stopped| stopped.is_none())
                    })
            }) else {
                return false;
            };
            let Ok(delivery) = serde_json::from_str::<Delivery>(&row.mail.delivery) else {
                return false;
            };
            let sender = WakeSender {
                route: delivery.sender.route.target(),
                node: delivery.sender.node,
                external: delivery.sender.external,
                ingress_token: delivery.sender.ingress_token,
            };
            if let Some(admission) = &state.wakes.admission
                && let Err(reason) = admission.admit(
                    &pin.agent,
                    &sender,
                    row.mail.chain.as_ref().map(|chain| chain.chain_id.as_str()),
                )
            {
                let _ = state.store.note_problem(row.id, &reason);
                return false;
            }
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
            .unwrap_or_else(|| WakeRequest::Deferred {
                reason: WAKE_TIMEOUT.into(),
            });
        let mut state = lock(&self.state);
        if let Some(reservation) = state.wakes.reservations.get_mut(&pin.agent) {
            reservation.running = false;
            let multiplier = 1_u32
                .checked_shl(reservation.attempts.saturating_sub(1))
                .unwrap_or(MAX_WAKE_BACKOFF_MULTIPLIER)
                .min(MAX_WAKE_BACKOFF_MULTIPLIER);
            reservation.retry_after_ms = (self.options.clock)()
                .saturating_add(DRAIN_RETRY_DELAY.as_millis() as u64 * u64::from(multiplier));
        }
        if let WakeRequest::Deferred { reason } | WakeRequest::Refused { reason } = &result {
            let _ = state.store.note_problem(row, reason);
        }
        !matches!(result, WakeRequest::Refused { .. })
    }
}
