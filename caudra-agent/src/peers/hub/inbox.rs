//! What the hub's owner decides of the held mail its inbox lists. The hub
//! never decides: it asks the node holding the message for a review, then
//! hands the owner's decision back to it, whose inbound policy stays the
//! authority.

use std::fmt::Write;

use caudra_storage::mail::{Admission as StoredAdmission, AdmissionStatus, QueuedMail};
use sha2::{Digest, Sha256};
use thiserror::Error;

use super::{MailFrame, MailRouter, MailStore, Owner, RouterState, lock};
use crate::native::{WireHeldReview, WirePeerDecision, WirePeerDecisionResult};
use crate::peers::{NO_PEER, NOT_HELD, STALE_REVIEW};

/// Bytes of the admission token's digest a revision shows.
const REVISION_BYTES: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum InboxRefusal {
    #[error("The hub holds no such held message")]
    NotHeld,
    #[error("{STALE_REVIEW}")]
    Stale,
    #[error("The machine holding the message is not linked to the hub")]
    Unreachable,
    /// The node's inbound policy refused the decision.
    #[error("{0}")]
    Refused(String),
    #[error("{0}")]
    Store(String),
}

/// A held message's review by the node holding it. `revision` names the
/// admission it reviewed, which a decision must still match.
#[derive(Debug, Clone, PartialEq)]
pub struct HubReview {
    pub revision: String,
    pub review: WireHeldReview,
}

impl<S: MailStore> MailRouter<S> {
    /// Asks the node holding queued row `row` for its review.
    pub async fn review_held(&self, row: i64) -> Result<HubReview, InboxRefusal> {
        let (revision, answer) = {
            let mut state = lock(&self.0.state);
            let (queued, owner) = state.held(row)?;
            let revision = revision(&queued_token(&queued));
            let answer = state.ask(owner, |id| MailFrame::Review {
                id,
                session: owner.session,
                message_id: queued.mail.message_id,
            })?;
            (revision, answer)
        };
        match self.answer(answer).await? {
            MailFrame::Reviewed { review, .. } => Ok(HubReview {
                revision,
                review: *review.map_err(refusal)?,
            }),
            _ => Err(InboxRefusal::Unreachable),
        }
    }

    /// Hands the owner's `decision` on row `row` to the node holding it,
    /// under the review it kept as `token`. Refused as stale once the row
    /// was admitted again since the review at `revision`.
    pub async fn decide_held(
        &self,
        row: i64,
        revision_seen: &str,
        token: u64,
        decision: WirePeerDecision,
    ) -> Result<WirePeerDecisionResult, InboxRefusal> {
        let (admission, answer) = {
            let mut state = lock(&self.0.state);
            let (queued, owner) = state.held(row)?;
            let admission = queued_token(&queued);
            if revision(&admission) != revision_seen {
                return Err(InboxRefusal::Stale);
            }
            let answer = state.ask(owner, |id| MailFrame::Decide {
                id,
                session: owner.session,
                token,
                decision,
            })?;
            (admission, answer)
        };
        let MailFrame::Decided { result, .. } = self.answer(answer).await? else {
            return Err(InboxRefusal::Unreachable);
        };
        let result = result.map_err(refusal)?;
        if result == WirePeerDecisionResult::Queued {
            // The node queued it behind its conversation, which settles it.
            let mut state = lock(&self.0.state);
            if state
                .held(row)
                .is_ok_and(|(queued, _)| queued_token(&queued) == admission)
            {
                let queued = StoredAdmission {
                    status: AdmissionStatus::Queued,
                    token: admission,
                    admitted_ms: (self.0.options.clock)(),
                };
                state
                    .store
                    .mark_admitted(row, &queued)
                    .map_err(InboxRefusal::Store)?;
            }
        }
        Ok(result)
    }

    async fn answer(
        &self,
        (owner, id, answer): (Owner, u64, flume::Receiver<MailFrame>),
    ) -> Result<MailFrame, InboxRefusal> {
        let answered = self
            .0
            .within(async { answer.recv_async().await.ok() })
            .await;
        if let Some(endpoint) = lock(&self.0.state).endpoints.get_mut(&owner.endpoint) {
            endpoint.asks.remove(&id);
        }
        answered.ok_or(InboxRefusal::Unreachable)
    }
}

impl<S: MailStore> RouterState<S> {
    /// Row `row` while a receiver holds it, and the session it was offered to.
    fn held(&mut self, row: i64) -> Result<(QueuedMail, Owner), InboxRefusal> {
        let queued = self
            .store
            .queued_row(row)
            .map_err(InboxRefusal::Store)?
            .filter(|queued| {
                queued
                    .admission
                    .as_ref()
                    .is_some_and(|admission| admission.status == AdmissionStatus::Held)
            })
            .ok_or(InboxRefusal::NotHeld)?;
        let owner = *self.offered.get(&row).ok_or(InboxRefusal::Unreachable)?;
        Ok((queued, owner))
    }

    /// Sends `owner`'s endpoint the frame `frame` makes of a fresh id.
    fn ask(
        &mut self,
        owner: Owner,
        frame: impl FnOnce(u64) -> MailFrame,
    ) -> Result<(Owner, u64, flume::Receiver<MailFrame>), InboxRefusal> {
        let linked = self
            .endpoints
            .get_mut(&owner.endpoint)
            .ok_or(InboxRefusal::Unreachable)?;
        let id = linked.next_forward;
        linked.next_forward += 1;
        linked
            .outbound
            .try_send(frame(id))
            .map_err(|_| InboxRefusal::Unreachable)?;
        let (answer, answered) = flume::bounded(1);
        linked.asks.insert(id, answer);
        Ok((owner, id, answered))
    }
}

fn queued_token(queued: &QueuedMail) -> String {
    queued
        .admission
        .as_ref()
        .map(|admission| admission.token.clone())
        .unwrap_or_default()
}

/// The admission `token` names, without telling the token itself.
fn revision(token: &str) -> String {
    Sha256::digest(token.as_bytes())[..REVISION_BYTES]
        .iter()
        .fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

fn refusal(reason: String) -> InboxRefusal {
    match reason.as_str() {
        STALE_REVIEW | NOT_HELD => InboxRefusal::Stale,
        NO_PEER => InboxRefusal::Unreachable,
        _ => InboxRefusal::Refused(reason),
    }
}
