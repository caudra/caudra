//! The host's hooks as a front end shows them: a section of the snapshot, the frame a
//! link sends each time the runtime announced an event or published another mirror, and the
//! copy that keeps both for the tab.

use std::mem;
use std::sync::{Arc, Weak};

use arc_swap::ArcSwapOption;
use caudra_hooks::snapshot::{HookEvent, HookState};
use flume::{Receiver, Sender, TrySendError};
use serde::{Deserialize, Serialize};
use smol::future;

use crate::session::{RunningHooks, SessionRuntimes, WeakRuntimes};

/// How many announced events a copy keeps for a tab that has yet to take them. A tab that fell
/// behind loses the oldest: the mirror stays right, and it reads that.
const COPIED_EVENTS: usize = 256;

/// The mirror the host's hook runtime published once it booted, `None` until then or
/// while the session runs none.
pub fn hook_section(runtimes: &SessionRuntimes) -> Option<HookState> {
    booted_state(runtimes).map(|state| HookState::clone(&state))
}

fn booted_state(runtimes: &SessionRuntimes) -> Option<Arc<HookState>> {
    runtimes
        .hooks()
        .map(|hooks| hooks.handle().clone())
        .filter(|handle| handle.is_booted())
        .map(|handle| handle.state())
}

/// What a link sends of the host's hooks since its last frame: every event the runtime
/// announced, and its mirror as it stands after them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireHooks {
    pub state: Option<HookState>,
    pub events: Vec<HookEvent>,
}

/// The host's hooks as one link follows them: the events the runtime announced since the
/// link subscribed, and the mirror as the link last sent it. It keeps none of the session's
/// runtimes running.
pub struct HookFeed {
    runtimes: WeakRuntimes,
    events: Receiver<HookEvent>,
    starts: Receiver<()>,
    pending: Vec<HookEvent>,
    sent: Option<Option<Arc<HookState>>>,
    closed: bool,
    boots: (Sender<()>, Receiver<()>),
    awaited: Weak<RunningHooks>,
}

impl HookFeed {
    /// Follows the hooks of `runtimes` from now on. Subscribe before the snapshot reads
    /// them, so an event announced in between still goes out after it.
    pub fn subscribe(runtimes: &SessionRuntimes) -> Self {
        Self {
            runtimes: runtimes.downgrade(),
            events: runtimes.subscribe(),
            starts: runtimes.watch_starts(),
            pending: Vec::new(),
            sent: None,
            closed: false,
            boots: flume::bounded(1),
            awaited: Weak::new(),
        }
    }

    /// Resolves once the runtime announced an event or booted, or the session started another.
    /// Never resolves once the session stopped announcing.
    pub async fn woken(&mut self) {
        if self.closed {
            return future::pending().await;
        }
        let announced = future::or(
            async { Some(self.events.recv_async().await) },
            future::or(
                async { self.boots.1.recv_async().await.ok().and(None) },
                async { self.starts.recv_async().await.err().map(Err) },
            ),
        )
        .await;
        match announced {
            Some(Ok(event)) => self.pending.push(event),
            Some(Err(_)) => self.closed = true,
            None => {}
        }
    }

    /// Takes the mirror as the snapshot about to be read shows it, so a change made in between
    /// still goes out after it.
    pub fn snapshot_taken(&mut self) {
        self.await_boot();
        self.sent = Some(self.booted_state());
    }

    /// The frame, when the runtime announced an event or published another mirror since the
    /// last one.
    pub fn frame(&mut self) -> Option<WireHooks> {
        self.await_boot();
        self.pending.extend(self.events.try_iter());
        let state = self.booted_state();
        let published = self.sent.as_ref().is_none_or(|sent| match (sent, &state) {
            (Some(sent), Some(state)) => !Arc::ptr_eq(sent, state),
            (sent, state) => sent.is_some() || state.is_some(),
        });
        if !published && self.pending.is_empty() {
            return None;
        }
        self.sent = Some(state.clone());
        Some(WireHooks {
            state: state.map(|state| HookState::clone(&state)),
            events: mem::take(&mut self.pending),
        })
    }

    fn booted_state(&self) -> Option<Arc<HookState>> {
        self.runtimes.upgrade().as_ref().and_then(booted_state)
    }

    /// Wakes the link once the runtime the session runs now booted, which publishes a mirror
    /// with no event to say so.
    fn await_boot(&mut self) {
        let Some(hooks) = self
            .runtimes
            .upgrade()
            .and_then(|runtimes| runtimes.hooks())
        else {
            return;
        };
        let handle = hooks.handle().clone();
        if handle.is_booted() || Weak::ptr_eq(&self.awaited, &Arc::downgrade(&hooks)) {
            return;
        }
        self.awaited = Arc::downgrade(&hooks);
        let booted = self.boots.0.clone();
        smol::spawn(async move {
            handle.booted().await;
            let _ = booted.try_send(());
        })
        .detach();
    }
}

/// What a copy keeps of the host's hooks: the mirror as the link last sent it, and the
/// events the runtime announced since, for the tab to take.
#[derive(Clone)]
pub struct CopiedHooks {
    pub state: Arc<ArcSwapOption<HookState>>,
    sender: Sender<HookEvent>,
    pub events: Receiver<HookEvent>,
}

impl Default for CopiedHooks {
    fn default() -> Self {
        let (sender, events) = flume::bounded(COPIED_EVENTS);
        Self {
            state: Arc::default(),
            sender,
            events,
        }
    }
}

impl CopiedHooks {
    pub fn mirror(&self, state: Option<HookState>) {
        self.state.store(state.map(Arc::new));
    }

    /// Keeps the mirror `frame` carries, then hands the tab each event it announced.
    pub fn take(&self, frame: WireHooks) {
        self.mirror(frame.state);
        for event in frame.events {
            self.announce(event);
        }
    }

    /// Hands `event` to the tab, dropping the oldest one it has yet to take when full.
    fn announce(&self, event: HookEvent) {
        let Err(TrySendError::Full(event)) = self.sender.try_send(event) else {
            return;
        };
        let _ = self.events.try_recv();
        let _ = self.sender.try_send(event);
    }
}

#[cfg(test)]
mod tests {
    use caudra_hooks::request::HookRequest;
    use caudra_hooks::snapshot::FiringStatus;

    use super::*;
    use crate::hooks::manager::RuntimeDeps;
    use crate::hooks::testing::HookFixture;
    use crate::session::work::{PlanEntry, SaveResponder};

    const GREETER: &str = "greeter";
    const ARMED_FIELDS: &str = r#"triggers: [{ kind: "armed" }]"#;
    const LOG_BODY: &str = r#"await log("seen");"#;
    const NO_RUNTIME: &str = "the session runs no hooks";
    const NOT_RELAYED: &str = "the first runtime never announced its firing";
    const DISARMS: &str = "the first runtime must disarm its hook";
    const NO_FRAME: &str = "the replaced runtime's mirror never went out";
    const NOT_RESTORED: &str = "the replaced runtime never announced the hook it restored";

    /// The mirror of a runtime started from `deps` once it booted.
    async fn boot(work: &SessionRuntimes, deps: RuntimeDeps) -> Arc<HookState> {
        let hooks = work.start_hooks(deps).await.expect(NO_RUNTIME);
        hooks.handle().booted().await;
        hooks.handle().state()
    }

    /// The link subscribes once the first runtime's firing went out, and the runtime that
    /// replaces it sends its whole mirror in the next frame, once.
    #[test]
    fn a_runtime_replaced_between_frames_sends_its_mirror_once() {
        smol::block_on(async {
            let fixture = HookFixture::default();
            let session_id = fixture.session_id();
            let work =
                SessionRuntimes::new(session_id, PlanEntry::Keep, SaveResponder::Subscribers);
            let relayed = work.subscribe();
            fixture.script(GREETER, ARMED_FIELDS, LOG_BODY);
            boot(&work, fixture.deps(session_id)).await;
            let first = work.hooks().expect(NO_RUNTIME);
            fixture.arm(first.handle(), GREETER).await;
            while !matches!(
                relayed.recv_async().await.expect(NOT_RELAYED),
                HookEvent::Firing { firing, .. } if firing.status == FiringStatus::Completed
            ) {}
            first
                .handle()
                .request(HookRequest::Disarm {
                    name: GREETER.into(),
                })
                .await
                .expect(DISARMS);
            let mut feed = HookFeed::subscribe(&work);
            feed.snapshot_taken();

            work.stop_hooks().await;
            let restored = work.subscribe();
            let replaced = boot(&work, fixture.deps(session_id)).await;
            while !matches!(
                restored.recv_async().await.expect(NOT_RESTORED),
                HookEvent::Hook(hook) if hook.name == GREETER
            ) {}

            let frame = feed.frame().expect(NO_FRAME);
            assert_eq!(frame.state.as_ref(), Some(&*replaced));
            assert_eq!(feed.frame(), None);
            work.shutdown(|| ()).await.unwrap();
        });
    }
}
