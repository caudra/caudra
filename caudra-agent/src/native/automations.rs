//! The host's automations as a front end shows them: a section of the snapshot, the frame a
//! link sends each time the runtime announced an event or published another mirror, and the
//! copy that keeps both for the tab.

use std::mem;
use std::sync::{Arc, Weak};

use arc_swap::ArcSwapOption;
use caudra_automation::snapshot::{AutomationEvent, AutomationState};
use flume::{Receiver, Sender, TrySendError};
use serde::{Deserialize, Serialize};
use smol::future;

use crate::session::{SessionAutomations, SessionRuntimes, WeakRuntimes};

/// How many announced events a copy keeps for a tab that has yet to take them. A tab that fell
/// behind loses the oldest: the mirror stays right, and it reads that.
const COPIED_EVENTS: usize = 256;

/// The mirror the host's automation runtime published once it booted, `None` until then or
/// while the session runs none.
pub fn automation_section(runtimes: &SessionRuntimes) -> Option<AutomationState> {
    booted_state(runtimes).map(|state| AutomationState::clone(&state))
}

fn booted_state(runtimes: &SessionRuntimes) -> Option<Arc<AutomationState>> {
    runtimes
        .automations()
        .map(|automations| automations.handle().clone())
        .filter(|handle| handle.is_booted())
        .map(|handle| handle.state())
}

/// What a link sends of the host's automations since its last frame: every event the runtime
/// announced, and its mirror as it stands after them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireAutomations {
    pub state: Option<AutomationState>,
    pub events: Vec<AutomationEvent>,
}

/// The host's automations as one link follows them: the events the runtime announced since the
/// link subscribed, and the mirror as the link last sent it. It keeps none of the session's
/// runtimes running.
pub struct AutomationFeed {
    runtimes: WeakRuntimes,
    events: Receiver<AutomationEvent>,
    starts: Receiver<()>,
    pending: Vec<AutomationEvent>,
    sent: Option<Option<Arc<AutomationState>>>,
    closed: bool,
    boots: (Sender<()>, Receiver<()>),
    awaited: Weak<SessionAutomations>,
}

impl AutomationFeed {
    /// Follows the automations of `runtimes` from now on. Subscribe before the snapshot reads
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
    pub fn frame(&mut self) -> Option<WireAutomations> {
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
        Some(WireAutomations {
            state: state.map(|state| AutomationState::clone(&state)),
            events: mem::take(&mut self.pending),
        })
    }

    fn booted_state(&self) -> Option<Arc<AutomationState>> {
        self.runtimes.upgrade().as_ref().and_then(booted_state)
    }

    /// Wakes the link once the runtime the session runs now booted, which publishes a mirror
    /// with no event to say so.
    fn await_boot(&mut self) {
        let Some(automations) = self
            .runtimes
            .upgrade()
            .and_then(|runtimes| runtimes.automations())
        else {
            return;
        };
        let handle = automations.handle().clone();
        if handle.is_booted() || Weak::ptr_eq(&self.awaited, &Arc::downgrade(&automations)) {
            return;
        }
        self.awaited = Arc::downgrade(&automations);
        let booted = self.boots.0.clone();
        smol::spawn(async move {
            handle.booted().await;
            let _ = booted.try_send(());
        })
        .detach();
    }
}

/// What a copy keeps of the host's automations: the mirror as the link last sent it, and the
/// events the runtime announced since, for the tab to take.
#[derive(Clone)]
pub struct CopiedAutomations {
    pub state: Arc<ArcSwapOption<AutomationState>>,
    sender: Sender<AutomationEvent>,
    pub events: Receiver<AutomationEvent>,
}

impl Default for CopiedAutomations {
    fn default() -> Self {
        let (sender, events) = flume::bounded(COPIED_EVENTS);
        Self {
            state: Arc::default(),
            sender,
            events,
        }
    }
}

impl CopiedAutomations {
    pub fn mirror(&self, state: Option<AutomationState>) {
        self.state.store(state.map(Arc::new));
    }

    /// Keeps the mirror `frame` carries, then hands the tab each event it announced.
    pub fn take(&self, frame: WireAutomations) {
        self.mirror(frame.state);
        for event in frame.events {
            self.announce(event);
        }
    }

    /// Hands `event` to the tab, dropping the oldest one it has yet to take when full.
    fn announce(&self, event: AutomationEvent) {
        let Err(TrySendError::Full(event)) = self.sender.try_send(event) else {
            return;
        };
        let _ = self.events.try_recv();
        let _ = self.sender.try_send(event);
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::automation::manager::RuntimeDeps;
    use crate::automation::testing::AutomationFixture;
    use crate::session::work::{PlanEntry, SaveResponder};

    const GREETER: &str = "greeter";
    const ARMED_FIELDS: &str = r#"triggers: [{ kind: "armed" }]"#;
    const LOG_BODY: &str = r#"await log("seen");"#;
    const NO_RUNTIME: &str = "the session runs no automations";
    const NOT_RELAYED: &str = "the first runtime never announced its script";
    const NO_FRAME: &str = "the replaced runtime's mirror never went out";

    async fn boot(work: &SessionRuntimes, deps: RuntimeDeps) -> Arc<AutomationState> {
        let automations = work.start_automations(deps).await.expect(NO_RUNTIME);
        automations.handle().booted().await;
        automations.handle().state()
    }

    /// A runtime that boots with none of the scripts the one it replaced ran announces nothing,
    /// so only its swapped mirror tells the link to send it. The link subscribes once the first
    /// runtime's one announcement went out, so the frame carries no event.
    #[test]
    fn a_runtime_replaced_between_frames_sends_its_mirror_once() {
        smol::block_on(async {
            let fixture = AutomationFixture::default();
            let greeter = fixture.script(&fixture.user_scripts(), GREETER, ARMED_FIELDS, LOG_BODY);
            let session_id = fixture.session_id();
            let work =
                SessionRuntimes::new(session_id, PlanEntry::Keep, SaveResponder::Subscribers);
            let relayed = work.subscribe();
            boot(&work, fixture.deps(session_id, &[])).await;
            relayed.recv_async().await.expect(NOT_RELAYED);
            let mut feed = AutomationFeed::subscribe(&work);
            feed.snapshot_taken();

            work.stop_automations().await;
            fs::remove_file(greeter).unwrap();
            let replaced = boot(&work, fixture.deps(session_id, &[])).await;

            let frame = feed.frame().expect(NO_FRAME);
            assert_eq!(frame.state.as_ref(), Some(&*replaced));
            assert_eq!(frame.events, []);
            assert_eq!(feed.frame(), None);
            work.shutdown(|| ()).await.unwrap();
        });
    }
}
