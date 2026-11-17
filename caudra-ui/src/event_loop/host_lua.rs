use caudra_acp::HostLua;
use caudra_acp::native::{HostPlanHandoff, Resolving};
use caudra_agent::session::control::{ForkedSession, HostImplemented};
use caudra_lua::EventHandle;
use caudra_storage::id::SessionId;
use flume::{Receiver, Sender};

/// Why a fork or a plan's implementation a controller across a link asked for did not open:
/// the tab running its source closed first.
pub(super) const TAB_CLOSED: &str =
    "the tab running the session closed before the new session opened";

/// Who hears the session a fork asked across a link became, once the asker can reach it.
pub(super) type AdoptedFork = Sender<Result<SessionId, String>>;

/// Who hears the session a plan's implementation asked across a link started in, once the
/// asker can reach it.
pub(super) type StartedPlan = Sender<Result<HostImplemented, String>>;

/// A fork a controller across a link asked of the tab holding `session`, which the loop opens
/// as it opens the tab's own.
pub(super) struct ForkAdoption {
    pub(super) session: SessionId,
    pub(super) fork: ForkedSession,
    pub(super) reply: AdoptedFork,
}

/// A plan a controller across a link asked the tab holding `session` to implement in a fresh
/// session, which the loop opens as it opens the tab's own Clear and implement beside a busy
/// session.
pub(super) struct PlanAdoption {
    pub(super) session: SessionId,
    pub(super) handoff: HostPlanHandoff,
    pub(super) reply: StartedPlan,
}

/// What a controller across a link asks of a tab that only the loop opens.
pub(super) enum HostAsk {
    Fork(Box<ForkAdoption>),
    Implement(Box<PlanAdoption>),
}

/// The channel the tabs' Lua hands what a controller across a link asked back to the loop on.
pub(super) struct HostAsks {
    pub(super) requests: Sender<HostAsk>,
    pub(super) received: Receiver<HostAsk>,
}

impl Default for HostAsks {
    fn default() -> Self {
        let (requests, received) = flume::unbounded();
        Self { requests, received }
    }
}

/// The TUI's own Lua, for a controller across a link of the tab holding `session`: a click
/// reaches the plugin that holds the buffer, and a fork or a plan's implementation opens beside
/// the tab, as the tab's own click, fork and Clear and implement do.
pub(super) struct TabLua {
    pub(super) session: SessionId,
    pub(super) lua: EventHandle,
    pub(super) asks: Sender<HostAsk>,
}

impl TabLua {
    /// Hands `ask`, made with the reply it answers on, to the loop, and waits for its answer.
    fn ask<T: Send + 'static>(
        &self,
        ask: impl FnOnce(Sender<Result<T, String>>) -> HostAsk,
    ) -> Resolving<T> {
        let (reply, answered) = flume::bounded(1);
        let asked = self.asks.send(ask(reply));
        Box::pin(async move {
            asked.map_err(|_| TAB_CLOSED.to_owned())?;
            answered
                .recv_async()
                .await
                .unwrap_or_else(|_| Err(TAB_CLOSED.to_owned()))
        })
    }
}

impl HostLua for TabLua {
    fn click(&self, buffer_id: u64, row: usize) -> Resolving<bool> {
        let lua = self.lua.clone();
        Box::pin(async move { Ok(lua.click_buffer(buffer_id, row).await) })
    }

    fn adopt_fork(&self, fork: ForkedSession) -> Resolving<SessionId> {
        let session = self.session;
        self.ask(|reply| {
            HostAsk::Fork(Box::new(ForkAdoption {
                session,
                fork,
                reply,
            }))
        })
    }

    fn implement(&self, handoff: HostPlanHandoff) -> Resolving<HostImplemented> {
        let session = self.session;
        self.ask(|reply| {
            HostAsk::Implement(Box::new(PlanAdoption {
                session,
                handoff,
                reply,
            }))
        })
    }
}
