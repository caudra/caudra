//! What a `caudra node` relays between the hub that manages its machine and
//! the TUIs linked to it: what the hub lends, its credentials, model
//! endpoints, MCP servers and shell variables, down to each TUI, and each
//! TUI's lease requests, quota readings and refusals up to the hub, whose
//! answers go back to the TUI that asked. A TUI holds what it leases in its
//! own memory, as it does over a link to the hub of its own.
//!
//! Only the hub that manages the machine lends, so the TUI takes what the
//! node relays as that hub's. A list told in no tenure ends what the hub
//! lent the TUI: the node tells it so once that hub's link ends or the hub
//! no longer manages the machine.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

#[cfg(unix)]
use caudra_link::control::LeaseOutcome;
use caudra_link::control::{Control, Message};
use caudra_link::identity::Locator;

use super::hub_leases::HubLeases;
#[cfg(unix)]
use super::hub_leases::LEASE_WITHDRAWN;

/// What the hub that manages the machine lends a node's TUIs, through the
/// node.
pub(crate) struct LendingRelay {
    /// The node's own leases, whose links reach each hub.
    leases: Arc<HubLeases>,
    relaying: Mutex<Relaying>,
}

/// Ends what a hub lent the TUIs once the code that heard its link stops,
/// however it stops.
pub(super) struct RelayedHub<'a> {
    relay: &'a LendingRelay,
    hub: &'a str,
}

impl Drop for RelayedHub<'_> {
    fn drop(&mut self) {
        self.relay.unlinked(self.hub);
    }
}

#[derive(Default)]
struct Relaying {
    /// The hub whose lending the TUIs hear, and what it told last.
    lender: Option<(String, Message)>,
    /// The control of each linked TUI, by the generation of its link.
    tuis: HashMap<u64, Control>,
    /// The generation of the TUI link that asked each request a hub has
    /// yet to answer, and that hub.
    asked: HashMap<Locator, (u64, String)>,
}

impl Relaying {
    fn lends(&self, hub: &str) -> bool {
        self.lender
            .as_ref()
            .is_some_and(|(lender, _)| lender == hub)
    }

    /// Forgets `hub` as the lender, if it was, and every request it has yet
    /// to answer, whose TUIs fail them as the lending ends.
    fn forget(&mut self, hub: &str) {
        if self.lends(hub) {
            self.lender = None;
        }
        self.asked.retain(|_, (_, asked)| asked != hub);
    }

    fn tell(&self, message: &Message) {
        for control in self.tuis.values() {
            if let Err(error) = control.send(message.clone()) {
                tracing::debug!(%error, "could not tell a TUI what its hub lends");
            }
        }
    }
}

impl LendingRelay {
    #[cfg(unix)]
    pub(crate) fn new(leases: Arc<HubLeases>) -> Self {
        Self {
            leases,
            relaying: Mutex::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Relaying> {
        self.relaying.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes `control` as the way to the TUI linked over the link of
    /// `generation`, and tells it what the hub that manages the machine
    /// lends now.
    #[cfg(unix)]
    pub(super) fn attach(&self, generation: u64, control: Control) {
        let mut relaying = self.lock();
        if let Some((_, told)) = &relaying.lender
            && let Err(error) = control.send(told.clone())
        {
            tracing::debug!(%error, "could not tell a TUI what its hub lends");
        }
        relaying.tuis.insert(generation, control);
    }

    /// Forgets the TUI linked over the link of `generation` and the
    /// requests it asked.
    #[cfg(unix)]
    pub(super) fn detach(&self, generation: u64) {
        let mut relaying = self.lock();
        relaying.tuis.remove(&generation);
        relaying.asked.retain(|_, (asker, _)| *asker != generation);
    }

    /// Tells every TUI `message`, which `hub` sent the node, when it is the
    /// list the hub that manages the machine lends, or that hub's
    /// withdrawal of a lease. A hub whose list the TUIs heard and that no
    /// longer manages the machine ends what it lent.
    pub(super) fn heard(&self, hub: &str, message: &Message) {
        let lending = matches!(message, Message::HubLending { .. });
        let manages = lending && self.leases.managing_hub().as_deref() == Some(hub);
        let mut relaying = self.lock();
        let relayed = match message {
            Message::HubLending { .. } if manages => {
                relaying.lender = Some((hub.to_owned(), message.clone()));
                message.clone()
            }
            Message::HubLending { .. } if relaying.lends(hub) => {
                relaying.forget(hub);
                ended()
            }
            Message::LeaseRevoked { .. } if relaying.lends(hub) => message.clone(),
            _ => return,
        };
        relaying.tell(&relayed);
    }

    /// The control of the TUI that asked `request`, which a hub answered,
    /// while that TUI is linked.
    pub(super) fn asker(&self, request: &Locator) -> Option<Control> {
        let mut relaying = self.lock();
        let (generation, _) = relaying.asked.remove(request)?;
        relaying.tuis.get(&generation).cloned()
    }

    /// Ends what `hub` lent the TUIs once the returned guard drops, as the
    /// code that heard its link stopped, unless a later link to it took the
    /// place of that one.
    pub(super) fn linked<'a>(&'a self, hub: &'a str) -> RelayedHub<'a> {
        RelayedHub { relay: self, hub }
    }

    fn unlinked(&self, hub: &str) {
        if self.leases.control(hub).is_some() {
            return;
        }
        let mut relaying = self.lock();
        let lent = relaying.lends(hub);
        relaying.forget(hub);
        if lent {
            relaying.tell(&ended());
        }
    }

    /// Sends `message`, which the TUI linked over the link of `generation`
    /// told the node, on to the hub whose lending the TUIs hear: a lease
    /// request, whose answer goes back to that TUI, a quota reading, or what
    /// the TUI refused of the list. A request while no such hub links is
    /// refused at once.
    #[cfg(unix)]
    pub(super) fn told_by(&self, generation: u64, message: Message) {
        let lender = self.lock().lender.as_ref().map(|(hub, _)| hub.clone());
        let reached =
            lender.and_then(|hub| self.leases.control(&hub).map(|control| (hub, control)));
        let Some((hub, control)) = reached else {
            if let Message::LeaseRequest { request, .. } = message
                && let Some(tui) = self.lock().tuis.get(&generation)
                && let Err(error) = tui.send(Message::Lease {
                    request,
                    outcome: LeaseOutcome::Refused {
                        code: LEASE_WITHDRAWN.to_owned(),
                    },
                })
            {
                tracing::debug!(%error, "could not refuse a TUI's lease request");
            }
            return;
        };
        let request = match &message {
            Message::LeaseRequest { request, .. } => Some(request.clone()),
            Message::QuotaReading { .. } | Message::HubProvidersRefused { .. } => None,
            _ => return,
        };
        if let Some(request) = &request {
            self.lock()
                .asked
                .insert(request.clone(), (generation, hub.clone()));
        }
        if let Err(error) = control.send(message) {
            tracing::debug!(%hub, %error, "could not pass a TUI's message on to its hub");
            if let Some(request) = request {
                self.lock().asked.remove(&request);
            }
        }
    }
}

/// What tells a TUI that the hub it heard lends no more.
fn ended() -> Message {
    Message::HubLending {
        tenure: None,
        credentials: Vec::new(),
        providers: Vec::new(),
        endpoints: Vec::new(),
        mcp: Vec::new(),
        variables: Vec::new(),
    }
}
