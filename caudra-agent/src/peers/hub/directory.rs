//! The persistent agents the hub knows beside its live sessions: those no
//! session holds now, whose mail it queues and may wake them for, as the
//! directory and the setup check list them.

use std::sync::Arc;

use caudra_config::InboundPolicy;
use caudra_storage::agents::Lifecycle;
use caudra_storage::id::SpaceId;
use caudra_storage::spaces::{ItemKind, split_scoped};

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

impl<S: MailStore> RouterState<S> {
    pub(super) fn directory(&mut self, viewer: SpaceId) -> (Vec<PeerInfo>, Vec<Registered>) {
        // The rows come first: a tree read before them would take an agent
        // created in between for one of General.
        let mut registered = self.registered(None);
        let Ok(tree) = self.tree() else {
            return Default::default();
        };
        let shared = |id| {
            tree.access(viewer, ItemKind::Agent, &format!("{id}"))
                .is_some()
        };
        let peers = self
            .listed()
            .into_iter()
            .filter_map(|mut peer| {
                if peer.space() != viewer {
                    let agent = self
                        .spoken_for(&peer.target)
                        .ok()?
                        .filter(|agent| shared(*agent))?;
                    peer.handle = Some(format!("{}#{agent}", peer.handle?));
                    peer.name.clear();
                    peer.cwd.clear();
                    peer.busy = false;
                    peer.blocked = false;
                    peer.inbound = InboundPolicy::Auto;
                    peer.groups.clear();
                    peer.topics.clear();
                    peer.broadcasts = false;
                    peer.status = None;
                }
                Some(peer)
            })
            .collect();
        registered.retain_mut(|row| {
            let agent = &mut row.agent;
            if agent.live || !shared(agent.agent) {
                return false;
            }
            let (home, name) = split_scoped(&agent.alias);
            if viewer == home {
                agent.alias = name.to_owned();
            } else {
                agent.alias = format!("{name}#{}", agent.agent);
                agent.cwd.clear();
                agent.node.clear();
                agent.reason = None;
                agent.wakeable = false;
            }
            true
        });
        (peers, registered)
    }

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
                    Some(AGENT_PAUSED.to_owned())
                } else if !revision.definition.enabled {
                    Some(AGENT_DISABLED.to_owned())
                } else if self.paused {
                    Some(HUB_PAUSED.to_owned())
                } else if self.wakes.host().is_none() {
                    Some(NO_WAKER.to_owned())
                } else {
                    let held = self.check_home(&agent.id).err();
                    held.map(|refusal| refusal.reason().to_owned())
                };
                Some(Registered {
                    agent: RegisteredAgent {
                        alias: subscriber.alias,
                        agent: agent.id,
                        node: self.label_of(&agent.node),
                        cwd: revision.definition.cwd,
                        live,
                        wakeable: reason.is_none(),
                        reason,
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
        self.status_in(node, None)
    }

    pub(super) fn status_in(&self, node: Option<&str>, viewer: Option<SpaceId>) -> HubStatus {
        let (registered, host, paused) = {
            let mut state = lock(&self.0.state);
            let mut registered = state.registered(node);
            let tree = state.tree().unwrap_or_default();
            registered.retain_mut(|entry| {
                let (home, alias) = split_scoped(&entry.agent.alias);
                entry.agent.alias = match viewer {
                    Some(_) => alias.to_owned(),
                    None => tree.name(&entry.agent.alias),
                };
                viewer.is_none_or(|space| space == home)
            });
            (registered, state.wakes.host().cloned(), state.paused)
        };
        HubStatus {
            hub: self.0.hub.clone(),
            paused,
            agents: reached(registered, host.as_ref()),
        }
    }
}
