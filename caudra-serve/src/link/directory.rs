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
use caudra_storage::sessions::{SessionName, persistent_session_titles, private_sessions};
use caudra_terminal_host::status::PaneState;
use futures_lite::io::AsyncWriteExt;
use serde::Deserialize;

use super::registry::{TUI_GRANT, node_id};
use super::{LinkHub, NodeKind, blocking};

const NO_DIRECTORY: &str = "the hub ended the channel before it sent what it lists";

/// The sessions a node runs that the asking process may attach to.
type Reachable = BTreeMap<SessionId, Listed>;

/// A session the asking process may attach to: what it does, and what the
/// directory calls it.
struct Listed {
    state: Option<PaneState>,
    title: Option<String>,
}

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
        let (records, private, shown, stored) = blocking(move || {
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
        let stored_title = |session: &SessionId| stored.get(session).cloned();
        let mut reachable: BTreeMap<String, Reachable> = BTreeMap::new();
        let own_reachable = reachable.entry(hub.clone()).or_default();
        for session in shown
            .into_iter()
            .filter(|session| !private.contains(&session.id))
        {
            let listed = Listed {
                state: session.activity.map(|activity| activity.state),
                title: named(session.name).or_else(|| stored_title(&session.id)),
            };
            own_reachable.insert(session.id, listed);
        }
        let mut announced_by_node = Vec::new();
        for (id, node) in self.linked().iter() {
            if node.kind != NodeKind::Local && !granted.contains(id.as_str()) {
                continue;
            }
            let sessions: Vec<_> = node
                .sessions
                .iter()
                .filter_map(|(&session, announced)| {
                    let held_by_asker = id == asker && announced.holder.instance == *instance;
                    let holder = node.holder(session).filter(|_| !held_by_asker)?;
                    (!holder.policy.paused && !private.contains(&session))
                        .then(|| (session, announced.state, named(announced.name.clone())))
                })
                .collect();
            announced_by_node.push((id.clone(), sessions, node.watched.projects()));
        }
        for (id, sessions, projects) in announced_by_node {
            let told: HashMap<SessionId, String> = projects
                .map(|projects| told_titles(&projects).into_iter().collect())
                .unwrap_or_default();
            let node_reachable = reachable.entry(id).or_default();
            for (session, state, title) in sessions {
                node_reachable.entry(session).or_insert_with(|| Listed {
                    state,
                    title: title
                        .or_else(|| stored_title(&session))
                        .or_else(|| told.get(&session).cloned()),
                });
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
                    .map(|(session, listed)| WireDirectorySession {
                        session,
                        title: listed.title.unwrap_or_default(),
                        state: listed.state.map(WirePaneState::from),
                    })
                    .collect(),
                node,
            })
            .collect();
        nodes.sort_by(|first, second| first.label.cmp(&second.label));
        Ok(WireDirectory { nodes })
    }

    /// What node `node` calls `session`, which it announced: see [`name_of`].
    pub(crate) fn session_title(&self, node: &str, session: SessionId) -> SessionName {
        let (announced, projects) = {
            let linked = self.linked();
            let Some(node) = linked.get(node) else {
                return SessionName::Untitled;
            };
            let Some(announced) = node.sessions.get(&session) else {
                return SessionName::Untitled;
            };
            (announced.name.clone(), node.watched.projects())
        };
        name_of(announced, projects.as_deref(), session)
    }
}

/// What a node calls a session it announced as `title`, else as the first
/// line of its first prompt, `prompt`. A blank title or the placeholder one
/// is none.
pub(super) fn announced_name(title: String, prompt: Option<String>) -> SessionName {
    match SessionName::title(Some(title)) {
        SessionName::Untitled => prompt
            .filter(|prompt| !prompt.trim().is_empty())
            .map_or(SessionName::Untitled, SessionName::Prompt),
        title => title,
    }
}

/// The name a node announced for `session`, read from its store as it
/// announces. Else the title the `projects` event data `projects` told when
/// last fetched, which says nothing of whether it was derived from the first
/// prompt, so it names the session only as a prompt does.
fn name_of(announced: SessionName, projects: Option<&str>, session: SessionId) -> SessionName {
    if announced != SessionName::Untitled {
        return announced;
    }
    let told = projects.and_then(|projects| {
        told_titles(projects)
            .into_iter()
            .find_map(|(id, title)| (id == session).then_some(title))
    });
    match SessionName::title(told) {
        SessionName::Title(told) => SessionName::Prompt(told),
        name => name,
    }
}

/// The text a directory lists for a session called `name`.
fn named(name: SessionName) -> Option<String> {
    match name {
        SessionName::Title(text) | SessionName::Prompt(text) => Some(text),
        SessionName::Untitled => None,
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
    use caudra_storage::sessions::SessionName;
    use caudra_terminal_host::status::PaneState;
    use serde_json::json;
    use test_case::test_case;

    use super::{announced_name, merge, name_of, told_titles};

    const HUB: &str = "hub";
    const HUB_LABEL: &str = "the hub as paired";
    const OTHER: &str = "other";
    const OTHER_LABEL: &str = "another node";
    const PROJECT_TITLE: &str = "in the project";
    const WORKTREE_TITLE: &str = "in a worktree";
    const ROOT: &str = "/work";
    const WORKTREE_ROOT: &str = "/work-tree";
    const TITLE: &str = "Fix the flaky test";
    const PROMPT: &str = "why does the test fail";
    const STALE: &str = "what the projects list last told";
    const OTHER_TITLE: &str = "another session";
    const PLACEHOLDER: &str = "New session";
    const BLANK: &str = "  ";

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

    #[test_case(TITLE, None, SessionName::Title(TITLE.into()) ; "a_title")]
    #[test_case("", Some(PROMPT), SessionName::Prompt(PROMPT.into()) ; "a_prompt")]
    #[test_case(TITLE, Some(PROMPT), SessionName::Title(TITLE.into()) ; "a_title_beats_a_prompt")]
    #[test_case(PLACEHOLDER, None, SessionName::Untitled ; "the_placeholder")]
    #[test_case("", Some(BLANK), SessionName::Untitled ; "a_blank_prompt")]
    #[test_case("", None, SessionName::Untitled ; "nothing")]
    fn an_announced_title_names_the_session(
        title: &str,
        prompt: Option<&str>,
        expected: SessionName,
    ) {
        assert_eq!(
            announced_name(title.to_owned(), prompt.map(str::to_owned)),
            expected
        );
    }

    #[test_case(SessionName::Title(TITLE.into()), Some(STALE), SessionName::Title(TITLE.into()) ; "an_announced_title_beats_a_stale_told_one")]
    #[test_case(SessionName::Prompt(PROMPT.into()), Some(STALE), SessionName::Prompt(PROMPT.into()) ; "an_announced_prompt_beats_a_told_title")]
    #[test_case(SessionName::Untitled, Some(STALE), SessionName::Prompt(STALE.into()) ; "a_told_title_names_what_was_announced_untitled_as_a_prompt")]
    #[test_case(SessionName::Untitled, Some(PLACEHOLDER), SessionName::Untitled ; "a_told_placeholder_is_none")]
    #[test_case(SessionName::Untitled, Some(BLANK), SessionName::Untitled ; "a_told_blank_title_is_none")]
    #[test_case(SessionName::Untitled, None, SessionName::Untitled ; "no_projects_told")]
    fn the_announced_name_wins_over_the_told_title(
        announced: SessionName,
        told: Option<&str>,
        expected: SessionName,
    ) {
        let (session, other) = (SessionId::generate(), SessionId::generate());
        let projects = told.map(|title| {
            json!({
                "tree": [{
                    "root": ROOT,
                    "sessions": [
                        { "id": other, "title": OTHER_TITLE },
                        { "id": session, "title": title },
                    ],
                }],
            })
            .to_string()
        });

        assert_eq!(name_of(announced, projects.as_deref(), session), expected);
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
