use caudra_agent::session::control::ControlError;
use caudra_storage::id::SessionId;
use flume::{Receiver, Sender, TryRecvError};

use super::SessionRuntime;

/// What a reply does to the tab that asked for it.
type Land = Box<dyn FnOnce(&mut SessionRuntime) + Send>;

/// A reply that came for a tab, which lands on it while the tab still has the session it asked
/// on attached as it was.
pub(super) struct TabReply {
    tab: SessionId,
    attachment: u64,
    land: Land,
}

/// The replies the tabs' sessions answer their commands with, which the loop lands as they
/// come without waiting for any of them.
pub(super) struct PendingReplies {
    sent: Sender<TabReply>,
    pub(super) received: Receiver<TabReply>,
}

impl Default for PendingReplies {
    fn default() -> Self {
        let (sent, received) = flume::unbounded();
        Self { sent, received }
    }
}

impl PendingReplies {
    /// Lands what `answer` comes to on `runtime` through `land`: at once when it came already,
    /// else on the loop once it comes.
    pub(super) fn land<T: Send + 'static>(
        &self,
        runtime: &mut SessionRuntime,
        answer: Receiver<Result<T, ControlError>>,
        land: impl FnOnce(&mut SessionRuntime, Result<T, ControlError>) + Send + 'static,
    ) {
        match answer.try_recv() {
            Ok(answered) => return land(runtime, answered),
            Err(TryRecvError::Disconnected) => return land(runtime, Err(ControlError::Closed)),
            Err(TryRecvError::Empty) => {}
        }
        self.land_when(runtime, async move {
            let answered = answer
                .recv_async()
                .await
                .unwrap_or(Err(ControlError::Closed));
            Box::new(move |runtime: &mut SessionRuntime| land(runtime, answered)) as Land
        });
    }

    /// Waits off the loop for the answers `runtime`'s tab asked its session for, each landing
    /// on the tab as it comes.
    pub(super) fn await_answers(&self, runtime: &mut SessionRuntime) {
        for answer in runtime.app.take_pending_answers() {
            self.land_when(runtime, async move {
                let landing = answer.await;
                Box::new(move |runtime: &mut SessionRuntime| landing(&mut runtime.app)) as Land
            });
        }
    }

    /// Lands what `landing` comes to on `runtime` once it comes, while the tab keeps the
    /// attachment it has now.
    fn land_when(
        &self,
        runtime: &SessionRuntime,
        landing: impl Future<Output = Land> + Send + 'static,
    ) {
        let (tab, attachment) = (runtime.id(), runtime.handles.attachment());
        let sent = self.sent.clone();
        smol::spawn(async move {
            let land = landing.await;
            let _ = sent.send(TabReply {
                tab,
                attachment,
                land,
            });
        })
        .detach();
    }
}

impl TabReply {
    /// Lands the reply on the tab among `sessions` that asked for it, unless that tab closed
    /// or attached anew since.
    pub(super) fn land(self, sessions: &mut [SessionRuntime]) {
        if let Some(runtime) = sessions.iter_mut().find(|runtime| {
            runtime.id() == self.tab && runtime.handles.attachment() == self.attachment
        }) {
            (self.land)(runtime);
        }
    }
}

/// Shows the tab why its session refused the command it answered.
pub(super) fn flash_refusal<T>(runtime: &mut SessionRuntime, answered: Result<T, ControlError>) {
    if let Err(error) = answered {
        runtime.app.flash(error.to_string());
    }
}

#[cfg(test)]
mod tests {
    use std::slice;
    use std::time::Duration;

    use caudra_agent::session::control::ControlReply;
    use test_case::test_case;

    use crate::event_loop::tests::idle_runtime_with_context;

    const LANDED: &str = "the reply landed";
    const REPLY_DEADLINE: Duration = Duration::from_secs(30);
    const NO_REPLY: &str = "the reply never came back to the loop";

    /// A reply lands on the tab that asked for it, unless the tab attached its session anew
    /// since it asked.
    #[test_case(false, Some(LANDED); "same_attachment")]
    #[test_case(true, None; "attached_anew")]
    fn a_reply_lands_only_on_the_attachment_that_asked(reattached: bool, shown: Option<&str>) {
        let (mut runtime, ctx) = idle_runtime_with_context();
        let (reply, answer) = ControlReply::<()>::channel();
        ctx.replies.land(&mut runtime, answer, |runtime, _| {
            runtime.app.flash(LANDED.into())
        });
        if reattached {
            runtime.open_session(&ctx).unwrap();
        }

        reply.send(Ok(()));
        ctx.replies
            .received
            .recv_timeout(REPLY_DEADLINE)
            .expect(NO_REPLY)
            .land(slice::from_mut(&mut runtime));

        assert_eq!(runtime.app.status_bar.flash_text(), shown);
        runtime.handles.cancel();
    }
}
