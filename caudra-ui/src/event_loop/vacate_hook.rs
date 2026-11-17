use caudra_agent::session::control::{ControlError, VacateHook, VacateRequest};
use caudra_storage::id::SessionId;
use flume::{Receiver, SendError, Sender};

/// A removal's request that the runtime of the tab holding `session` handed back to the loop.
pub(super) struct VacateAsk {
    pub(super) session: SessionId,
    pub(super) request: VacateRequest,
}

/// The channel the runtimes of the loop's tabs hand removals' requests back on.
pub(super) struct VacateAsks {
    pub(super) requests: Sender<VacateAsk>,
    pub(super) received: Receiver<VacateAsk>,
}

impl Default for VacateAsks {
    fn default() -> Self {
        let (requests, received) = flume::unbounded();
        Self { requests, received }
    }
}

/// The hook a tab's runtime takes a removal's request with: the loop decides how the tab
/// leaves, as for a request the tab hears itself.
pub(super) struct TabVacateHook {
    pub(super) session: SessionId,
    pub(super) requests: Sender<VacateAsk>,
}

impl VacateHook for TabVacateHook {
    fn vacate(&self, request: VacateRequest) {
        let ask = VacateAsk {
            session: self.session,
            request,
        };
        if let Err(SendError(VacateAsk { request, .. })) = self.requests.send(ask) {
            request.reply.send(Err(ControlError::Closed));
        }
    }
}
