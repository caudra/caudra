//! What a `caudra node` relays between the hub that manages its machine and
//! the TUIs linked to it: what the hub lends, its provider accounts, model
//! endpoints, MCP servers and shell variables, down to each TUI, and each
//! TUI's lease requests, quota readings and refusals up to the hub, whose
//! answers go back to the TUI that asked. A TUI holds what it leases in its
//! own memory, as it does over a link to the hub of its own.
//!
//! Only the hub that manages the machine lends, so the TUI takes what the
//! node relays as that hub's. A list told in no tenure ends what the hub
//! lent the TUI: the node tells it so once that hub's link ends or the hub
//! no longer manages the machine. A TUI that cannot take what the node
//! tells it loses its link, which ends what the hub lent it as surely.
//!
//! The node passes each lease request on under an id of its own, so two
//! TUIs that number their requests alike never take each other's answers.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
#[cfg(unix)]
use std::mem;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use caudra_link::control::{LeaseOutcome, Message};
use caudra_link::identity::Locator;
#[cfg(unix)]
use caudra_link::identity::random_id;
use caudra_link::{CloseCode, Link};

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
    /// The link of each linked TUI, by its generation.
    tuis: HashMap<u64, Link>,
    /// Each request a hub has yet to answer, by the id the node asked it
    /// under.
    asked: HashMap<Locator, Asked>,
}

/// A TUI's lease request the node passed on to a hub.
struct Asked {
    /// The id the TUI gave it.
    request: Locator,
    /// The generation of the TUI link that asked it.
    generation: u64,
    hub: String,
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
        self.asked.retain(|_, asked| asked.hub != hub);
    }

    fn tell(&self, message: &Message) {
        for link in self.tuis.values() {
            tell(link, message.clone());
        }
    }
}

/// Tells the TUI at the other end of `link` `message`, and closes the link
/// when it cannot take it, so the TUI drops what the hub lent rather than
/// keep what the hub may have withdrawn.
fn tell(link: &Link, message: Message) {
    if let Err(error) = link.control().send(message) {
        tracing::warn!(%error, "closed the link of a TUI that could not hear what its hub lends");
        link.close(CloseCode::SlowConsumer);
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

    /// Takes `link` as the way to the TUI linked over it, the link of
    /// `generation`, and tells it what the hub that manages the machine
    /// lends now.
    #[cfg(unix)]
    pub(super) fn attach(&self, generation: u64, link: Link) {
        let mut relaying = self.lock();
        if let Some((_, told)) = &relaying.lender {
            tell(&link, told.clone());
        }
        relaying.tuis.insert(generation, link);
    }

    /// Forgets the TUI linked over the link of `generation` and the
    /// requests it asked.
    #[cfg(unix)]
    pub(super) fn detach(&self, generation: u64) {
        let mut relaying = self.lock();
        relaying.tuis.remove(&generation);
        relaying
            .asked
            .retain(|_, asked| asked.generation != generation);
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

    /// Passes `outcome`, `hub`'s answer to `request`, on to the TUI that
    /// asked it, under the TUI's own id. Gives `outcome` back when no TUI
    /// asked `hub` that, as for the node's own requests.
    pub(super) fn answered(
        &self,
        hub: &str,
        request: &Locator,
        outcome: LeaseOutcome,
    ) -> Option<LeaseOutcome> {
        let mut relaying = self.lock();
        let asked = match relaying.asked.entry(request.clone()) {
            Entry::Occupied(asked) if asked.get().hub == hub => asked.remove(),
            _ => return Some(outcome),
        };
        if let Some(link) = relaying.tuis.get(&asked.generation) {
            tell(
                link,
                Message::Lease {
                    request: asked.request,
                    outcome,
                },
            );
        }
        None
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
    /// request, under an id of the node's own, whose answer goes back to
    /// that TUI, a quota reading, or what the TUI refused of the list. A
    /// request while no such hub links is refused at once.
    #[cfg(unix)]
    pub(super) fn told_by(&self, generation: u64, mut message: Message) {
        let lender = self.lock().lender.as_ref().map(|(hub, _)| hub.clone());
        let reached =
            lender.and_then(|hub| self.leases.control(&hub).map(|control| (hub, control)));
        let upstream = match (&reached, &mut message) {
            (Some(_), Message::LeaseRequest { request, .. }) => match random_id() {
                Ok(upstream) => Some((mem::replace(request, upstream.clone()), upstream)),
                Err(error) => {
                    tracing::warn!(%error, "could not number a TUI's lease request");
                    return self.refuse(generation, request.clone());
                }
            },
            (None, Message::LeaseRequest { request, .. }) => {
                return self.refuse(generation, request.clone());
            }
            (_, Message::QuotaReading { .. } | Message::HubProvidersRefused { .. }) => None,
            _ => return,
        };
        let Some((hub, control)) = reached else {
            return;
        };
        if let Some((request, upstream)) = &upstream {
            self.lock().asked.insert(
                upstream.clone(),
                Asked {
                    request: request.clone(),
                    generation,
                    hub: hub.clone(),
                },
            );
        }
        if let Err(error) = control.send(message) {
            tracing::debug!(%hub, %error, "could not pass a TUI's message on to its hub");
            if let Some((request, upstream)) = upstream {
                self.lock().asked.remove(&upstream);
                self.refuse(generation, request);
            }
        }
    }

    /// Refuses `request`, which the TUI linked over the link of
    /// `generation` asked, as no hub lends.
    #[cfg(unix)]
    fn refuse(&self, generation: u64, request: Locator) {
        if let Some(link) = self.lock().tuis.get(&generation) {
            tell(
                link,
                Message::Lease {
                    request,
                    outcome: LeaseOutcome::Refused {
                        code: LEASE_WITHDRAWN.to_owned(),
                    },
                },
            );
        }
    }
}

/// What tells a TUI that the hub it heard lends no more.
fn ended() -> Message {
    Message::HubLending {
        tenure: None,
        provider_accounts: Vec::new(),
        providers: Vec::new(),
        endpoints: Vec::new(),
        mcp: Vec::new(),
        variables: Vec::new(),
    }
}
