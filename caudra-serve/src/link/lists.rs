//! The lists of each linked node as the event streams tell them. A node's
//! processes say how often each list changed; the hub fetches each list
//! that moved once, over the node's own routes, as a page would.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::mem;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::extract::Request;
use caudra_browser::wire::{InstallProgress, TabSummary};
use caudra_link::control::{Counter, ProcessKind};
use caudra_link::identity::Locator;
use caudra_storage::id::{SessionId, SpaceId};
use caudra_storage::sessions::SessionDatabase;
use caudra_storage::spaces::{HubTree, SpaceError};
use http::StatusCode;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::time;

use super::{Announced, LinkError, LinkHub, Selection, blocking};
use crate::access::{Action, Requester, Resource, Target, authorize};
use crate::auth::{HubCaller, Principal};
use crate::browser::{BrowserState, status_path};
use crate::events::{Lists, told_projects, told_terminals};
use crate::node::{Caller, NodeLookup};
use crate::projects::PROJECTS_PATH;
use crate::terminal::TERMINALS_PATH;

/// The most a list a node answers may hold.
const MAX_LIST_BYTES: usize = 4 * 1024 * 1024;
/// How long one list may take to arrive before the hub keeps what it had.
const FETCH_WITHIN: Duration = Duration::from_secs(10);
/// The field naming the process that listed a project of a linked node.
const INSTANCE_FIELD: &str = "instance";
/// The field naming the spaces of a project, its home first.
const SPACES_FIELD: &str = "spaces";
/// The field with the registry's ID of a project, sent only beside its spaces.
const PROJECT_ID_FIELD: &str = "project_id";

/// How often each list of a node changed, as one of its processes last
/// said.
#[derive(Clone, Copy)]
pub(super) struct Heard {
    pub revision: Counter,
    pub projects: Counter,
    pub sessions: Counter,
    pub terminals: Counter,
    pub browsers: Counter,
    pub computers: Counter,
}

/// The lists of a node to fetch next.
#[derive(Clone, Copy, Default)]
struct Wanted {
    projects: bool,
    terminals: bool,
    browsers: bool,
}

impl Wanted {
    fn any(self) -> bool {
        self.projects || self.terminals || self.browsers
    }
}

/// A node's lists as last fetched, and what to fetch next.
#[derive(Default)]
pub(super) struct Watched {
    lists: Lists,
    wanted: Wanted,
    /// The projects whose browser the node last said it tells of.
    browser_projects: BTreeSet<String>,
    /// The number of the fetch running for the node.
    fetching: Option<u64>,
}

/// What one fetch found, `None` for each list it did not get.
struct Fetched {
    projects: Option<Arc<str>>,
    terminals: Option<Arc<str>>,
    /// The projects asked for, and the browsers of those that answered.
    browsers: Option<(BTreeSet<String>, Vec<BrowserState>)>,
}

/// What `GET /browser/<project>/status` answers that a stream tells.
#[derive(Deserialize)]
struct BrowserStatus {
    running: bool,
    profile: Option<String>,
    tabs: Vec<TabSummary>,
    install: InstallProgress,
}

#[cfg(test)]
impl Watched {
    /// A node's lists as though its projects were last fetched as `projects`.
    pub(super) fn told(projects: &str) -> Self {
        Self {
            lists: Lists {
                projects: Some(Arc::from(projects)),
                ..Lists::default()
            },
            ..Self::default()
        }
    }
}

impl Watched {
    /// The `projects` event data the node's projects were last fetched as.
    pub(super) fn projects(&self) -> Option<Arc<str>> {
        self.lists.projects.clone()
    }

    /// The node's session list may have changed, and its projects embed it.
    pub(super) fn sessions_moved(&mut self) {
        self.wanted.projects = true;
        if let Some(clock) = &mut self.lists.clock {
            *clock += 1;
        }
    }

    /// A process of the node left, and the projects it listed with it.
    pub(super) fn process_left(&mut self) {
        self.wanted.projects = true;
    }

    /// The number of a fetch to start, unless one runs or nothing is wanted.
    pub(super) fn start(&mut self, hub: &LinkHub) -> Option<u64> {
        if self.fetching.is_some() || !self.wanted.any() {
            return None;
        }
        let number = hub.fetches.fetch_add(1, Ordering::Relaxed);
        self.fetching = Some(number);
        Some(number)
    }

    /// Takes what fetch `number` found. A list it did not get keeps what
    /// was fetched before; a browser no longer asked for goes.
    fn settle(&mut self, fetched: Fetched) {
        if let Some(projects) = fetched.projects {
            self.lists.projects = Some(projects);
        }
        if let Some(terminals) = fetched.terminals {
            self.lists.terminals = Some(terminals);
        }
        if let Some((asked, found)) = fetched.browsers {
            self.lists
                .browsers
                .retain(|project, _| asked.contains(project));
            for browser in found {
                self.lists.browsers.insert(browser.project.clone(), browser);
            }
        }
    }
}

/// What the session lists show of each session a node announced: which,
/// and the kind of process that holds it.
pub(super) fn listed(sessions: &BTreeMap<SessionId, Announced>) -> Vec<(SessionId, ProcessKind)> {
    sessions
        .iter()
        .map(|(&session, announced)| (session, announced.holder.kind.clone()))
        .collect()
}

/// Names the spaces of `project`, as its node told them, as the hub knows them
/// now. One the hub does not know is left out.
fn resolve_spaces(project: &mut Value, spaces: &HubTree) {
    let Value::Object(fields) = project else {
        return;
    };
    let Some(told) = fields.remove(SPACES_FIELD) else {
        return;
    };
    let told: Vec<SpaceId> = serde_json::from_value(told).unwrap_or_default();
    let mut known = Vec::new();
    for space in told.into_iter().filter_map(|space| spaces.resolve(space)) {
        if !known.contains(&space) {
            known.push(space);
        }
    }
    if known.is_empty() {
        fields.remove(PROJECT_ID_FIELD);
    } else {
        fields.insert(SPACES_FIELD.to_owned(), json!(known));
    }
}

impl LinkHub {
    /// The lists of each linked node that said how they changed.
    pub(crate) fn lists(&self) -> BTreeMap<String, Lists> {
        self.linked()
            .iter()
            .filter(|(_, node)| node.watched.lists.clock.is_some())
            .map(|(id, node)| (id.clone(), node.watched.lists.clone()))
            .collect()
    }

    /// Notes how often the lists of node `id` changed, as its process
    /// `instance` says, and fetches each that moved since it last said,
    /// every list when it said nothing before on this link.
    pub(super) fn hear_changed(
        self: &Arc<Self>,
        id: &str,
        instance: &Locator,
        heard: Heard,
        browser_projects: Vec<String>,
    ) {
        let mut linked = self.linked();
        let Some(node) = linked.get_mut(id) else {
            return;
        };
        let Some(attached) = node
            .instances
            .iter_mut()
            .find(|attached| attached.instance == *instance)
        else {
            return;
        };
        let before = attached.heard;
        if before.is_some_and(|before| before.revision >= heard.revision) {
            return;
        }
        attached.heard = Some(heard);
        let moved = |count: fn(&Heard) -> Counter| {
            before.is_none_or(|before| count(&before) != count(&heard))
        };
        let watched = &mut node.watched;
        watched.lists.clock.get_or_insert_default();
        if moved(|heard| heard.sessions) {
            watched.sessions_moved();
        }
        watched.wanted.projects |= moved(|heard| heard.projects);
        watched.wanted.terminals |= moved(|heard| heard.terminals);
        watched.wanted.browsers |= moved(|heard| heard.browsers);
        if heard.computers != Counter::default() && moved(|heard| heard.computers) {
            *watched.lists.computers.get_or_insert_default() += 1;
        }
        watched.browser_projects = browser_projects.into_iter().collect();
        let fetch = watched.start(self);
        drop(linked);
        self.fetch(id, fetch);
        self.changed.notify_one();
    }

    /// Starts fetch `number` of node `id`'s lists, when there is one.
    pub(super) fn fetch(self: &Arc<Self>, id: &str, number: Option<u64>) {
        if let Some(number) = number {
            tokio::spawn(Arc::clone(self).fetch_lists(id.to_owned(), number));
        }
    }

    /// Fetches what node `id` wants fetched, again while more is wanted,
    /// until node `id` goes or another fetch takes over.
    async fn fetch_lists(self: Arc<Self>, id: String, number: u64) {
        while let Some((wanted, asked, instances)) = self.next_fetch(&id, number) {
            let projects = if wanted.projects {
                self.fetched_projects(&id, &instances)
                    .await
                    .map(|tree| told_projects(&id, &tree))
            } else {
                None
            };
            let terminals = if wanted.terminals {
                self.fetched::<Value>(&id, None, TERMINALS_PATH)
                    .await
                    .map(|terminals| told_terminals(&id, &terminals))
            } else {
                None
            };
            let browsers = if wanted.browsers {
                let found = self.fetched_browsers(&id, &asked).await;
                Some((asked, found))
            } else {
                None
            };
            let fetched = Fetched {
                projects,
                terminals,
                browsers,
            };
            let mut linked = self.linked();
            let Some(node) = linked
                .get_mut(&id)
                .filter(|node| node.watched.fetching == Some(number))
            else {
                return;
            };
            node.watched.settle(fetched);
            drop(linked);
            self.changed.notify_one();
        }
    }

    /// What fetch `number` of node `id` fetches next, the projects whose
    /// browser it asks for, and the node's processes; `None`, and the fetch
    /// done, once nothing is.
    fn next_fetch(
        &self,
        id: &str,
        number: u64,
    ) -> Option<(Wanted, BTreeSet<String>, Vec<Locator>)> {
        let mut linked = self.linked();
        let node = linked.get_mut(id)?;
        let watched = &mut node.watched;
        if watched.fetching != Some(number) {
            return None;
        }
        if !watched.wanted.any() {
            watched.fetching = None;
            return None;
        }
        Some((
            mem::take(&mut watched.wanted),
            watched.browser_projects.clone(),
            node.serving()
                .map(|attached| attached.instance.clone())
                .collect(),
        ))
    }

    /// The projects each process of node `id` lists, each naming the
    /// process and its spaces as the hub knows them; `None` unless every
    /// process answered and the hub could read its spaces.
    async fn fetched_projects(&self, id: &str, instances: &[Locator]) -> Option<Vec<Value>> {
        let mut tree = Vec::new();
        for instance in instances {
            let listed = self
                .fetched::<Vec<Value>>(id, Some(instance), PROJECTS_PATH)
                .await?;
            tree.extend(listed.into_iter().map(|mut project| {
                if let Value::Object(fields) = &mut project {
                    fields.insert(INSTANCE_FIELD.to_owned(), instance.to_string().into());
                }
                project
            }));
        }
        if tree
            .iter()
            .any(|project| project.get(SPACES_FIELD).is_some())
        {
            let spaces = self
                .own_spaces()
                .await
                .inspect_err(|error| tracing::warn!(node = %id, %error, "could not read the spaces a node's projects are in"))
                .ok()?;
            for project in &mut tree {
                resolve_spaces(project, &spaces);
            }
        }
        Some(tree)
    }

    async fn own_spaces(&self) -> Result<HubTree, LinkError> {
        let store = self.store.clone();
        let read = blocking(move || {
            let database = SessionDatabase::open_state(&store).map_err(SpaceError::from)?;
            database.spaces().tree_and_gone()
        });
        Ok(read.await?.map_err(io::Error::other)?)
    }

    async fn fetched_browsers(&self, id: &str, projects: &BTreeSet<String>) -> Vec<BrowserState> {
        let mut found = Vec::new();
        for project in projects {
            if let Some(status) = self
                .fetched::<BrowserStatus>(id, None, &status_path(project))
                .await
            {
                found.push(BrowserState {
                    project: project.clone(),
                    running: status.running,
                    profile: status.profile,
                    tabs: status.tabs,
                    install: status.install,
                });
            }
        }
        found
    }

    /// What node `id`, or its process `instance`, answers a `GET` of `path`
    /// with, as a page of this hub would ask it; `None` when it refuses,
    /// fails, or takes too long.
    async fn fetched<T: DeserializeOwned>(
        &self,
        id: &str,
        instance: Option<&Locator>,
        path: &str,
    ) -> Option<T> {
        let asked = async {
            let mut selection = Selection::default().for_http(path, false)?;
            selection.instance = instance.map(Locator::to_string);
            let NodeLookup::Found(node, scopes) = self.lookup(id, &selection).await else {
                return None;
            };
            let target = Target {
                id,
                scopes: &scopes,
            };
            let resource = Resource::Routes(selection.service);
            authorize(Requester::Hub, target, resource, Action::Read).ok()?;
            let mut request = Request::new(Body::empty());
            *request.uri_mut() = path.parse().ok()?;
            request.extensions_mut().insert(Caller {
                principal: Some(Principal::Hub(HubCaller {
                    hub: self.acceptor.identity().node_id().to_string(),
                    on_behalf_of: None,
                })),
                same_origin: true,
                session: None,
            });
            let response = node.http(request).await;
            if response.status() != StatusCode::OK {
                tracing::debug!(node = %id, path, status = %response.status(), "a node did not list");
                return None;
            }
            let body = to_bytes(response.into_body(), MAX_LIST_BYTES).await.ok()?;
            serde_json::from_slice(&body)
                .inspect_err(|error| tracing::debug!(node = %id, path, %error, "a node listed what it should not"))
                .ok()
        };
        time::timeout(FETCH_WITHIN, asked).await.ok().flatten()
    }
}
