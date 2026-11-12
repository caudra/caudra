use caudra_acp::HostLua;
use caudra_acp::native::Resolving;
use caudra_agent::session::control::ForkedSession;
use caudra_lua::EventHandle;
use caudra_storage::id::CaudraId;
use flume::{Receiver, Sender};

/// Why a fork a controller across a link asked for did not open: the tab running its source
/// closed first.
pub(super) const TAB_CLOSED: &str = "the tab running the session closed before the fork opened";

/// Who hears the session a fork asked across a link became, once the asker can reach it.
pub(super) type AdoptedFork = Sender<Result<CaudraId, String>>;

/// A fork a controller across a link asked of the tab holding `session`, which the loop opens
/// as it opens the tab's own.
pub(super) struct ForkAdoption {
    pub(super) session: CaudraId,
    pub(super) fork: ForkedSession,
    pub(super) reply: AdoptedFork,
}

/// The channel the tabs' Lua hands forks asked across a link back to the loop on.
pub(super) struct ForkAdoptions {
    pub(super) requests: Sender<ForkAdoption>,
    pub(super) received: Receiver<ForkAdoption>,
}

impl Default for ForkAdoptions {
    fn default() -> Self {
        let (requests, received) = flume::unbounded();
        Self { requests, received }
    }
}

/// The TUI's own Lua, for a controller across a link of the tab holding `session`: a click
/// reaches the plugin that holds the buffer, and a fork opens beside the tab, as the tab's own
/// click and fork do.
pub(super) struct TabLua {
    pub(super) session: CaudraId,
    pub(super) lua: EventHandle,
    pub(super) forks: Sender<ForkAdoption>,
}

impl HostLua for TabLua {
    fn click(&self, buffer_id: u64, row: usize) -> Resolving<bool> {
        let lua = self.lua.clone();
        Box::pin(async move { Ok(lua.click_buffer(buffer_id, row).await) })
    }

    fn adopt_fork(&self, fork: ForkedSession) -> Resolving<CaudraId> {
        let (reply, adopted) = flume::bounded(1);
        let asked = self.forks.send(ForkAdoption {
            session: self.session,
            fork,
            reply,
        });
        Box::pin(async move {
            asked.map_err(|_| TAB_CLOSED.to_owned())?;
            adopted
                .recv_async()
                .await
                .unwrap_or_else(|_| Err(TAB_CLOSED.to_owned()))
        })
    }
}
