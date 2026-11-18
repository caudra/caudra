//! What a linked process may attach to (R-6DISCOVER). A `native` channel that names no session
//! asks the hub, which answers one [`WireDirectory`] frame and ends the channel. Only a process
//! the hub would open sessions for asks: the channel is refused, as every native channel is,
//! without the `tui` grant. The hub lists the sessions its own host shows, which leaves private
//! ones out, and those a process of a node holding the grant announced, while that process
//! stays linked and its remote control is not paused. It never lists a session under a
//! private lease, or one the asking process holds.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;

use caudra_agent::native::{
    NATIVE_PROTOCOL_VERSION, WireDirectory, WireDirectoryNode, WireDirectorySession, WirePaneState,
    read_frame, write_frame,
};
use caudra_link::identity::{Locator, random_id};
use caudra_link::{ChannelKind, Link, LinkError, OpenHeader, Responder};
use caudra_storage::id::SessionId;
use caudra_storage::sessions::{persistent_session_titles, private_sessions};
use caudra_terminal_host::status::PaneState;
use futures_lite::io::AsyncWriteExt;
use serde::Deserialize;

use super::registry::{TUI_GRANT, node_id};
use super::{LinkHub, NodeKind, blocking};

const NO_DIRECTORY: &str = "the hub ended the channel before it sent what it lists";

/// The sessions a node runs that the asking process may attach to, each with what it does.
type Reachable = BTreeMap<SessionId, Option<PaneState>>;

/// What a `projects` list tells of each session it embeds.
#[derive(Deserialize)]
struct ToldProjects {
    tree: Vec<ToldProject>,
}

#[derive(Deserialize)]
struct ToldProject {
    sessions: Vec<ToldSession>,
    worktrees: Option<Vec<ToldWorktree>>,
}

#[derive(Deserialize)]
struct ToldWorktree {
    sessions: Vec<ToldSession>,
}

#[derive(Deserialize)]
struct ToldSession {
    id: SessionId,
    title: String,
}

impl LinkHub {
    /// Answers process `instance` of node `asker`, whose channel names no session, what it
    /// may attach to through this hub, then ends the channel.
    pub(super) async fn serve_directory(
        &self,
        asker: &str,
        instance: &Locator,
        responder: Responder,
    ) {
        let directory = match self.directory(asker, instance).await {
            Ok(directory) => directory,
            Err(error) => {
                tracing::warn!(node = %asker, %error, "could not list what a node may attach to");
                let _ = responder.refuse(error.close_code());
                return;
            }
        };
        let Ok(mut channel) = responder.accept().await else {
            return;
        };
        let told = match write_frame(&mut channel, &directory).await {
            Ok(()) => channel.close().await,
            Err(error) => Err(error),
        };
        if let Err(error) = told {
            tracing::debug!(node = %asker, %error, "a node's directory channel ended early");
        }
    }

    /// The sessions process `instance` of node `asker` may attach to, the hub's own node
    /// first, then each other by its label.
    async fn directory(&self, asker: &str, instance: &Locator) -> Result<WireDirectory, LinkError> {
        let own = self.own.get().map(|own| own.sessions.clone());
        let (pairing, store) = (self.pairing.clone(), self.store.clone());
        let (records, private, shown, mut titles) = blocking(move || {
            (
                pairing.registry.list(),
                private_sessions(&store),
                own.map(|own| own.sessions()).unwrap_or_default(),
                persistent_session_titles(&store),
            )
        })
        .await?;
        let records = records?;
        let private = private.map_err(|error| LinkError::Io(io::Error::other(error)))?;
        let granted: HashSet<&str> = records
            .iter()
            .filter(|record| record.scopes.contains(TUI_GRANT))
            .map(|record| record.id.as_str())
            .collect();
        let mut labels: HashMap<&str, &str> = records
            .iter()
            .map(|record| (record.id.as_str(), record.label()))
            .collect();
        let hub = node_id(self.acceptor.identity());
        let mut reachable: BTreeMap<String, Reachable> = BTreeMap::new();
        let own_reachable = reachable.entry(hub.clone()).or_default();
        for session in shown
            .into_iter()
            .filter(|session| !private.contains(&session.id))
        {
            own_reachable.insert(session.id, session.activity.map(|activity| activity.state));
            if !session.title.is_empty() {
                titles.insert(session.id, session.title);
            }
        }
        let mut listed = Vec::new();
        for (id, node) in self.linked().iter() {
            if node.kind != NodeKind::Local && !granted.contains(id.as_str()) {
                continue;
            }
            let sessions = node.sessions.iter().filter_map(|(&session, announced)| {
                let held_by_asker = id == asker && announced.holder.instance == *instance;
                let holder = node.holder(session).filter(|_| !held_by_asker)?;
                (!holder.policy.paused && !private.contains(&session))
                    .then_some((session, announced.state))
            });
            let node_reachable = reachable.entry(id.clone()).or_default();
            for (session, state) in sessions {
                node_reachable.entry(session).or_insert(state);
            }
            listed.extend(node.watched.projects());
        }
        for projects in listed {
            for (session, title) in told_titles(&projects) {
                titles.entry(session).or_insert(title);
            }
        }
        let mut nodes: Vec<WireDirectoryNode> = reachable
            .into_iter()
            .filter(|(_, sessions)| !sessions.is_empty())
            .map(|(node, sessions)| WireDirectoryNode {
                label: (node != hub)
                    .then(|| labels.remove(node.as_str()).unwrap_or(&node).to_owned()),
                sessions: sessions
                    .into_iter()
                    .map(|(session, state)| WireDirectorySession {
                        session,
                        title: titles.remove(&session).unwrap_or_default(),
                        state: state.map(WirePaneState::from),
                    })
                    .collect(),
                node,
            })
            .collect();
        nodes.sort_by(|first, second| first.label.cmp(&second.label));
        Ok(WireDirectory { nodes })
    }

    pub(crate) fn session_title(&self, node: &str, session: SessionId) -> Option<String> {
        let (projects, announced) = {
            let linked = self.linked();
            let node = linked.get(node)?;
            let announced = node.sessions.get(&session)?.title.clone();
            (node.watched.projects(), announced)
        };
        projects
            .and_then(|projects| {
                told_titles(&projects).into_iter().find_map(|(id, title)| {
                    (id == session && !title.trim().is_empty()).then_some(title)
                })
            })
            .or_else(|| (!announced.trim().is_empty()).then_some(announced))
    }
}

/// The title of each session the `projects` event data `projects` embeds.
fn told_titles(projects: &str) -> Vec<(SessionId, String)> {
    let Ok(told) = serde_json::from_str::<ToldProjects>(projects) else {
        tracing::debug!("a node's projects list named no session titles");
        return Vec::new();
    };
    told.tree
        .into_iter()
        .flat_map(|project| {
            let worktrees = project.worktrees.unwrap_or_default();
            project
                .sessions
                .into_iter()
                .chain(worktrees.into_iter().flat_map(|worktree| worktree.sessions))
        })
        .map(|session| (session.id, session.title))
        .collect()
}

/// Asks the hub at the other end of `link`, as controller `controller`, what this process may
/// attach to through it.
pub(super) async fn read_directory(
    link: &Link,
    controller: &str,
) -> Result<WireDirectory, LinkError> {
    let header = OpenHeader {
        native_version: Some(NATIVE_PROTOCOL_VERSION),
        ..OpenHeader::new(
            ChannelKind::Native,
            random_id()?.to_string(),
            controller.to_owned(),
        )
    };
    let mut channel = link.open(header).await?;
    read_frame(&mut channel)
        .await?
        .ok_or(LinkError::Protocol(NO_DIRECTORY))
}

/// Adds what a hub listed in `listed` to `into`, naming a node the hub left unnamed, which is
/// the hub itself, `hub`. A node or session `into` lists already keeps what it lists.
pub(super) fn merge(into: &mut WireDirectory, listed: WireDirectory, hub: Option<&str>) {
    for mut node in listed.nodes {
        node.label = node.label.or_else(|| hub.map(str::to_owned));
        match into.nodes.iter_mut().find(|known| known.node == node.node) {
            Some(known) => {
                let unknown: Vec<_> = node
                    .sessions
                    .into_iter()
                    .filter(|session| {
                        !known
                            .sessions
                            .iter()
                            .any(|held| held.session == session.session)
                    })
                    .collect();
                known.sessions.extend(unknown);
            }
            None => into.nodes.push(node),
        }
    }
}

#[cfg(test)]
mod tests {
    use caudra_agent::native::{
        WireDirectory, WireDirectoryNode, WireDirectorySession, WirePaneState,
    };
    use caudra_storage::id::SessionId;
    use caudra_terminal_host::status::PaneState;
    use serde_json::json;

    use super::{merge, told_titles};

    const HUB: &str = "hub";
    const HUB_LABEL: &str = "the hub as paired";
    const OTHER: &str = "other";
    const OTHER_LABEL: &str = "another node";
    const PROJECT_TITLE: &str = "in the project";
    const WORKTREE_TITLE: &str = "in a worktree";
    const ROOT: &str = "/work";
    const WORKTREE_ROOT: &str = "/work-tree";

    fn session(session: SessionId, state: Option<PaneState>) -> WireDirectorySession {
        WireDirectorySession {
            session,
            title: String::new(),
            state: state.map(WirePaneState::from),
        }
    }

    fn node(
        node: &str,
        label: Option<&str>,
        sessions: Vec<WireDirectorySession>,
    ) -> WireDirectoryNode {
        WireDirectoryNode {
            node: node.to_owned(),
            label: label.map(str::to_owned),
            sessions,
        }
    }

    #[test]
    fn a_projects_list_titles_the_sessions_of_each_project_and_worktree() {
        let (in_project, in_worktree) = (SessionId::generate(), SessionId::generate());
        let projects = json!({
            "node": HUB,
            "tree": [{
                "root": ROOT,
                "sessions": [{ "id": in_project, "title": PROJECT_TITLE, "cwd": ROOT }],
                "worktrees": [{
                    "root": WORKTREE_ROOT,
                    "sessions": [{ "id": in_worktree, "title": WORKTREE_TITLE, "cwd": WORKTREE_ROOT }],
                }],
            }],
        });

        let titles = told_titles(&projects.to_string());

        assert_eq!(
            titles,
            [
                (in_project, PROJECT_TITLE.to_owned()),
                (in_worktree, WORKTREE_TITLE.to_owned()),
            ]
        );
    }

    #[test]
    fn a_second_hub_adds_only_what_the_first_did_not_list_and_names_itself_as_paired() {
        let (shared, only_second, own) = (
            SessionId::generate(),
            SessionId::generate(),
            SessionId::generate(),
        );
        let mut known = WireDirectory {
            nodes: vec![node(OTHER, Some(OTHER_LABEL), vec![session(shared, None)])],
        };
        let second = WireDirectory {
            nodes: vec![
                node(HUB, None, vec![session(own, None)]),
                node(
                    OTHER,
                    Some(OTHER_LABEL),
                    vec![
                        session(shared, Some(PaneState::Working)),
                        session(only_second, None),
                    ],
                ),
            ],
        };

        merge(&mut known, second, Some(HUB_LABEL));

        assert_eq!(
            known.nodes,
            [
                node(
                    OTHER,
                    Some(OTHER_LABEL),
                    vec![session(shared, None), session(only_second, None)],
                ),
                node(HUB, Some(HUB_LABEL), vec![session(own, None)]),
            ]
        );
    }
}
