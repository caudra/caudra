//! The persistent agents the hub knows beside its live sessions: those no
//! session holds now, whose mail it queues and may wake them for, as the
//! directory and the setup check list them.

use std::sync::Arc;

use caudra_storage::agents::Lifecycle;

use super::super::PeerInfo;
use super::super::mail::{HubStatus, MailFrame, RegisteredAgent, fit_list, fit_peers};
use super::{MAX_DIRECTORY, MailRouter, MailStore, RouterState, WakeHost, lock};

pub const AGENT_PAUSED: &str = "Its owner paused it. Mail queues until they resume it";
pub const AGENT_DISABLED: &str =
    "Its definition is disabled, so mail queues until it is enabled again";
pub const HUB_PAUSED: &str =
    "The hub's owner paused mail. It queues until they run `caudra message resume`";
pub const NO_WAKER: &str =
    "This hub wakes no agent, so mail queues until a session of the agent runs";
pub const NODE_UNLINKED: &str =
    "No Caudra process on its machine is linked to the hub, so mail queues until one links";

/// A registered agent and the node id of its machine, which the wake host
/// asks about.
pub(super) struct Registered {
    agent: RegisteredAgent,
    node: String,
}

impl Registered {
    pub(super) fn live(&self) -> bool {
        self.agent.live
    }
}

impl<S: MailStore> RouterState<S> {
    /// The persistent agents pinned to `node`, or to every machine, by alias.
    /// Whether their machine could open them is left to [`reached`].
    pub(super) fn registered(&mut self, node: Option<&str>) -> Vec<Registered> {
        let subscribers = match self.store.subscribers() {
            Ok(subscribers) => subscribers,
            Err(error) => {
                tracing::warn!(%error, "persistent agents not read");
                return Vec::new();
            }
        };
        let mut registered: Vec<Registered> = subscribers
            .into_iter()
            .filter_map(|subscriber| {
                let agent = self.store.agent(&subscriber.agent).ok().flatten()?;
                if node.is_some_and(|node| node != agent.node) {
                    return None;
                }
                let revision = self.store.revision(&agent.id).ok().flatten()?;
                let live = self
                    .owners
                    .get(&subscriber.alias)
                    .is_some_and(|owner| owner.listed);
                let reason = if agent.lifecycle == Lifecycle::Paused {
                    Some(AGENT_PAUSED)
                } else if !revision.definition.enabled {
                    Some(AGENT_DISABLED)
                } else if self.paused {
                    Some(HUB_PAUSED)
                } else if self.wakes.host().is_none() {
                    Some(NO_WAKER)
                } else {
                    None
                };
                Some(Registered {
                    agent: RegisteredAgent {
                        alias: subscriber.alias,
                        agent: agent.id,
                        node: self.label_of(&agent.node),
                        cwd: revision.definition.cwd,
                        live,
                        wakeable: reason.is_none(),
                        reason: reason.map(str::to_owned),
                    },
                    node: agent.node,
                })
            })
            .collect();
        registered.sort_by(|left, right| left.agent.alias.cmp(&right.agent.alias));
        registered
    }
}

/// `registered` once `host` said which machines it could wake an agent on
/// now, live ones first, then those the hub may wake, then the rest. Call it
/// outside the router's lock: the host reads its own links.
pub(super) fn reached(
    registered: Vec<Registered>,
    host: Option<&Arc<dyn WakeHost>>,
) -> Vec<RegisteredAgent> {
    let mut agents: Vec<RegisteredAgent> = registered
        .into_iter()
        .map(|Registered { mut agent, node }| {
            if agent.wakeable && !host.is_some_and(|host| host.reaches(&node)) {
                agent.wakeable = false;
                agent.reason = Some(NODE_UNLINKED.into());
            }
            agent
        })
        .collect();
    agents.sort_by_key(|agent| (!agent.live, !agent.wakeable));
    agents
}

/// The directory frame answering the list `id`: the live sessions, then as
/// many agents asleep as the directory and the frame still hold.
pub(super) fn directory_frame(
    id: u64,
    mut peers: Vec<PeerInfo>,
    mut asleep: Vec<RegisteredAgent>,
) -> MailFrame {
    peers.truncate(MAX_DIRECTORY);
    fit_peers(&mut peers, |peers| MailFrame::Peers {
        id,
        peers,
        asleep: Vec::new(),
    });
    asleep.truncate(MAX_DIRECTORY - peers.len());
    fit_list(&mut asleep, |asleep| MailFrame::Peers {
        id,
        peers: peers.clone(),
        asleep,
    });
    MailFrame::Peers { id, peers, asleep }
}

impl<S: MailStore> MailRouter<S> {
    /// The hub, whether its owner paused mail, and the persistent agents
    /// pinned to `node`, or to every machine.
    pub fn status(&self, node: Option<&str>) -> HubStatus {
        let (registered, host, paused) = {
            let mut state = lock(&self.0.state);
            (
                state.registered(node),
                state.wakes.host().cloned(),
                state.paused,
            )
        };
        HubStatus {
            hub: self.0.hub.clone(),
            paused,
            agents: reached(registered, host.as_ref()),
        }
    }
}
