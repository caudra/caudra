//! The peer registration a tab follows: its session's own, or its host's as the tab's copy
//! shows it. A copy reads what its host's link last sent at once, and asks the host the rest.

use std::future::Future;
use std::sync::Arc;

use caudra_agent::native::{CopiedPeer, PeerCopy};
use caudra_agent::peers::setup::HubReach;
use caudra_agent::peers::{
    AssignedWork, ChannelPage, ChannelSummary, HeldReview, HistoryVersion, ManagedWork,
    MessageChannel, PeerAnswer, PeerCommand, PeerDecision, PeerDecisionResult, PeerDescriptor,
    PeerInboxSnapshot, PeerInfo, PeerReviewToken, PeerSession, PeerSummary, SkippedWork,
    WorkAction, WorkGroup, WorkNotice, WorkReported,
};
use caudra_agent::session::control::{ControlError, ControlReply, SessionCommand, SessionControl};
use caudra_config::InboundPolicy;
use caudra_storage::id::SessionId;
use caudra_storage::sessions::StoredPeerControls;
use futures_lite::future::Boxed;

const OTHER_ANSWER: &str = "The host answered a peer command with another command's answer";

/// The registration a tab follows.
#[derive(Clone)]
pub(crate) enum FollowedPeer {
    Live(PeerSession),
    Copied(CopiedRegistration),
}

/// The host's registration as the tab's copy last had it, with the control that asks the host
/// to act on it.
#[derive(Clone)]
pub(crate) struct CopiedRegistration {
    pub(crate) peer: CopiedPeer,
    pub(crate) state: Arc<PeerCopy>,
    pub(crate) control: Arc<dyn SessionControl>,
}

/// What the registration answers: at once in process, once its host answered on a copy.
pub(crate) enum Answer<T> {
    Now(Result<T, String>),
    Later(Boxed<Result<T, String>>),
}

impl<T: Send + 'static> Answer<T> {
    fn later(
        asking: Boxed<Result<PeerAnswer, String>>,
        take: impl FnOnce(PeerAnswer) -> Option<T> + Send + 'static,
    ) -> Self {
        Self::Later(Box::pin(async move {
            take(asking.await?).ok_or_else(|| OTHER_ANSWER.to_owned())
        }))
    }
}

impl CopiedRegistration {
    /// Asks the host to run `command` on its registration.
    fn ask(&self, command: PeerCommand) -> Boxed<Result<PeerAnswer, String>> {
        let (reply, answer) = ControlReply::channel();
        let sent = self
            .control
            .request(SessionCommand::Peer { command, reply }.into());
        Box::pin(async move {
            sent.map_err(|error| error.to_string())?;
            answer
                .recv_async()
                .await
                .unwrap_or(Err(ControlError::Closed))
                .map_err(|error| error.to_string())?
        })
    }
}

fn done(answer: PeerAnswer) -> Option<()> {
    (answer == PeerAnswer::Done).then_some(())
}

/// Whether the host ran what `asking` asked, of a command that answers nothing more.
async fn ran(asking: Boxed<Result<PeerAnswer, String>>) -> Result<(), String> {
    done(asking.await?).ok_or_else(|| OTHER_ANSWER.to_owned())
}

impl FollowedPeer {
    /// Whether `other` is the same registration, which a new one never is.
    pub(crate) fn same_registration(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Live(live), Self::Live(other)) => live.is(other),
            (Self::Copied(copy), Self::Copied(other)) => {
                copy.state.registration == other.state.registration
            }
            _ => false,
        }
    }

    pub(crate) fn session_id(&self) -> SessionId {
        match self {
            Self::Live(live) => live.session_id(),
            Self::Copied(copy) => copy.state.descriptor.session_id,
        }
    }

    pub(crate) fn descriptor(&self) -> PeerDescriptor {
        match self {
            Self::Live(live) => live.descriptor(),
            Self::Copied(copy) => copy.state.descriptor.clone(),
        }
    }

    pub(crate) fn controls(&self) -> StoredPeerControls {
        match self {
            Self::Live(live) => live.controls(),
            Self::Copied(copy) => copy.state.controls.clone(),
        }
    }

    pub(crate) fn handle(&self) -> Option<String> {
        match self {
            Self::Live(live) => live.handle(),
            Self::Copied(copy) => copy.state.handle.clone(),
        }
    }

    pub(crate) fn held_count(&self) -> usize {
        match self {
            Self::Live(live) => live.held_count(),
            Self::Copied(copy) => copy.state.held_count,
        }
    }

    pub(crate) fn has_pending(&self) -> bool {
        match self {
            Self::Live(live) => live.has_pending(),
            Self::Copied(copy) => copy.state.has_pending,
        }
    }

    pub(crate) fn inbox_snapshot(&self) -> Result<PeerInboxSnapshot, String> {
        match self {
            Self::Live(live) => live.inbox_snapshot(),
            Self::Copied(copy) => copy.state.inbox.clone(),
        }
    }

    pub(crate) fn groups(&self) -> Vec<String> {
        match self {
            Self::Live(live) => live.groups(),
            Self::Copied(copy) => copy.state.controls.groups.clone(),
        }
    }

    /// What became of the session's group work since the last call, which a copy's link took
    /// for it alone.
    pub(crate) fn take_work(&self) -> (Vec<WorkNotice>, Vec<WorkReported>) {
        match self {
            Self::Live(live) => (live.take_work_notices(), live.take_work_reports()),
            Self::Copied(copy) => copy.peer.take_work(),
        }
    }

    pub(crate) fn history_version(
        &self,
    ) -> impl Future<Output = Result<HistoryVersion, String>> + Send + 'static {
        let peer = self.clone();
        async move {
            match peer {
                Self::Live(live) => live.history_version().await,
                Self::Copied(copy) => copy.peer.history_version().await,
            }
        }
    }

    pub(crate) fn message_channels(
        &self,
    ) -> impl Future<Output = Result<Vec<ChannelSummary>, String>> + Send + 'static {
        let peer = self.clone();
        async move {
            match peer {
                Self::Live(live) => live.message_channels().await,
                Self::Copied(copy) => copy.peer.message_channels().await,
            }
        }
    }

    /// A page of `channel`, or of the topic thread whose first message is
    /// `thread`.
    pub(crate) fn channel_messages(
        &self,
        channel: MessageChannel,
        thread: Option<i64>,
        before: Option<i64>,
        limit: usize,
    ) -> impl Future<Output = Result<ChannelPage, String>> + Send + 'static {
        let peer = self.clone();
        async move {
            match (thread, channel) {
                (Some(root), MessageChannel::Topic(topic)) => match peer {
                    Self::Live(live) => live.thread_messages(topic, root, before, limit).await,
                    Self::Copied(copy) => {
                        copy.peer.thread_messages(topic, root, before, limit).await
                    }
                },
                (_, channel) => match peer {
                    Self::Live(live) => live.channel_messages(channel, before, limit).await,
                    Self::Copied(copy) => copy.peer.channel_messages(channel, before, limit).await,
                },
            }
        }
    }

    pub(crate) fn list_named(
        &self,
    ) -> impl Future<Output = Result<Vec<PeerSummary>, String>> + Send + 'static {
        let peer = self.clone();
        async move {
            match peer {
                Self::Live(live) => live.list_named().await,
                Self::Copied(copy) => copy.peer.list_named().await,
            }
        }
    }

    /// Where the session's mail goes, which only its own registration
    /// reads: a copy's host keeps that to itself.
    pub(crate) fn hub_reach(&self) -> Option<impl Future<Output = HubReach> + Send + 'static> {
        let Self::Live(live) = self else {
            return None;
        };
        let live = live.clone();
        Some(async move { live.hub_reach().await })
    }

    pub(crate) fn list(
        &self,
    ) -> impl Future<Output = Result<Vec<PeerInfo>, String>> + Send + 'static {
        let peer = self.clone();
        async move {
            match peer {
                Self::Live(live) => live.list().await,
                Self::Copied(copy) => copy.peer.list().await,
            }
        }
    }

    pub(crate) fn owned_work(
        &self,
    ) -> impl Future<Output = Result<Vec<AssignedWork>, String>> + Send + 'static {
        let peer = self.clone();
        async move {
            match peer {
                Self::Live(live) => live.owned_work().await,
                Self::Copied(copy) => copy.peer.owned_work().await,
            }
        }
    }

    pub(crate) fn skipped_work(
        &self,
    ) -> impl Future<Output = Result<Vec<SkippedWork>, String>> + Send + 'static {
        let peer = self.clone();
        async move {
            match peer {
                Self::Live(live) => live.skipped_work().await,
                Self::Copied(copy) => copy.peer.skipped_work().await,
            }
        }
    }

    pub(crate) fn consumer_groups(
        &self,
    ) -> impl Future<Output = Result<Vec<WorkGroup>, String>> + Send + 'static {
        let peer = self.clone();
        async move {
            match peer {
                Self::Live(live) => live.consumer_groups().await,
                Self::Copied(copy) => copy.peer.consumer_groups().await,
            }
        }
    }

    pub(crate) fn review_held(&self, message_id: &str) -> Answer<HeldReview> {
        match self {
            Self::Live(live) => Answer::Now(live.review_held(message_id)),
            Self::Copied(copy) => {
                let (peer, message_id) = (copy.peer.clone(), message_id.to_owned());
                Answer::Later(Box::pin(async move { peer.review_held(&message_id).await }))
            }
        }
    }

    pub(crate) fn decide_held(
        &self,
        token: &PeerReviewToken,
        decision: PeerDecision,
    ) -> Answer<PeerDecisionResult> {
        match self {
            Self::Live(live) => Answer::Now(live.decide_held(token, decision)),
            Self::Copied(copy) => Answer::later(
                copy.ask(PeerCommand::Decide {
                    token: token.clone(),
                    decision,
                }),
                |answer| match answer {
                    PeerAnswer::Decided(result) => Some(result),
                    _ => None,
                },
            ),
        }
    }

    pub(crate) fn set_inbound(&self, policy: InboundPolicy) -> Answer<()> {
        match self {
            Self::Live(live) => Answer::Now(live.set_inbound(policy)),
            Self::Copied(copy) => Answer::later(copy.ask(PeerCommand::SetInbound(policy)), done),
        }
    }

    pub(crate) fn set_subscriptions(&self, topics: Vec<String>, broadcasts: bool) -> Answer<()> {
        match self {
            Self::Live(live) => Answer::Now(live.set_subscriptions(topics, broadcasts)),
            Self::Copied(copy) => Answer::later(
                copy.ask(PeerCommand::SetSubscriptions { topics, broadcasts }),
                done,
            ),
        }
    }

    pub(crate) fn leave_group(&self, group: &str) -> Answer<()> {
        match self {
            Self::Live(live) => Answer::Now(live.leave_group(group)),
            Self::Copied(copy) => {
                Answer::later(copy.ask(PeerCommand::LeaveGroup(group.to_owned())), done)
            }
        }
    }

    /// Offers the newest unseen message on each subscribed topic to the session's next turn.
    pub(crate) fn catch_up(&self) -> impl Future<Output = Result<(), String>> + Send + 'static {
        let peer = self.clone();
        async move {
            match peer {
                Self::Live(live) => live.catch_up().await,
                Self::Copied(copy) => ran(copy.ask(PeerCommand::CatchUp)).await,
            }
        }
    }

    pub(crate) fn join_group(
        &self,
        group: String,
    ) -> impl Future<Output = Result<(), String>> + Send + 'static {
        let peer = self.clone();
        async move {
            match peer {
                Self::Live(live) => live.join_group(&group).await,
                Self::Copied(copy) => ran(copy.ask(PeerCommand::JoinGroup(group))).await,
            }
        }
    }

    pub(crate) fn manage_work(
        &self,
        work: String,
        action: WorkAction,
    ) -> impl Future<Output = Result<ManagedWork, String>> + Send + 'static {
        let peer = self.clone();
        async move {
            match peer {
                Self::Live(live) => live.manage_work(&work, action).await,
                Self::Copied(copy) => {
                    match copy.ask(PeerCommand::ManageWork { work, action }).await? {
                        PeerAnswer::Managed(managed) => Ok(managed),
                        _ => Err(OTHER_ANSWER.to_owned()),
                    }
                }
            }
        }
    }
}
