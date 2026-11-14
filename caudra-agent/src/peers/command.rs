//! What a controller asks of a session's peer registration, as the session's own tab does in
//! process.

use caudra_config::InboundPolicy;

use super::{
    ManagedWork, PeerDecision, PeerDecisionResult, PeerReviewToken, PeerSession, WorkAction,
};

/// What a controller asks of the session's peer registration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerCommand {
    /// Approves or rejects the held message a review's token names.
    Decide {
        token: PeerReviewToken,
        decision: PeerDecision,
    },
    SetInbound(InboundPolicy),
    SetSubscriptions {
        topics: Vec<String>,
        broadcasts: bool,
    },
    /// Offers the newest unseen message on each subscribed topic to the next turn.
    CatchUp,
    JoinGroup(String),
    LeaveGroup(String),
    ManageWork {
        work: String,
        action: WorkAction,
    },
}

/// What the registration made of a [`PeerCommand`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerAnswer {
    Done,
    Decided(PeerDecisionResult),
    Managed(ManagedWork),
}

impl PeerCommand {
    /// Whether the command lets the session start a turn or brings input to its next one, as a
    /// prompt does.
    pub fn starts_turns(&self) -> bool {
        match self {
            Self::Decide { decision, .. } => *decision == PeerDecision::Approve,
            Self::ManageWork { action, .. } => *action == WorkAction::Retry,
            Self::SetSubscriptions { .. } | Self::CatchUp | Self::JoinGroup(_) => true,
            Self::SetInbound(_) | Self::LeaveGroup(_) => false,
        }
    }

    /// Whether the command lets peers start the session's turns without a person's review.
    pub fn admits_unreviewed(&self) -> bool {
        matches!(
            self,
            Self::SetInbound(InboundPolicy::Auto | InboundPolicy::Accept)
        )
    }

    pub async fn run(self, peer: &PeerSession) -> Result<PeerAnswer, String> {
        let done = |()| PeerAnswer::Done;
        match self {
            Self::Decide { token, decision } => {
                peer.decide_held(&token, decision).map(PeerAnswer::Decided)
            }
            Self::SetInbound(policy) => peer.set_inbound(policy).map(done),
            Self::SetSubscriptions { topics, broadcasts } => {
                peer.set_subscriptions(topics, broadcasts).map(done)
            }
            Self::CatchUp => peer.catch_up().await.map(done),
            Self::JoinGroup(group) => peer.join_group(&group).await.map(done),
            Self::LeaveGroup(group) => peer.leave_group(&group).map(done),
            Self::ManageWork { work, action } => peer
                .manage_work(&work, action)
                .await
                .map(PeerAnswer::Managed),
        }
    }
}
