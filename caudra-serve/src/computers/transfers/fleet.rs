//! Group reviewed computer identities by the machine owning their writable draft. Every
//! machine answers on its own: one that fails never hides another's job.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::extract::State;
use axum::{Extension, Json};
use caudra_computer::registry::transfer::Review;
use caudra_storage::computers::{ComputerKind, ReviewedFollower, TemplateSource};
use caudra_storage::id::ComputerId;
use futures_util::future::join_all;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{AppState, CHANGED, Caller, EXPORTS, Refusal, Remote, conflict, sync};
use crate::computers::updates::{PATH, PROTOCOL};

const NO_ITEMS: &str = "Choose one or more computers to update.";
const DETACHED: &str = "A detached mirror has no draft to update.";
const PLAN: &str = "plan";
const START: &str = "start";
const STATUS: &str = "status";
const CANCEL: &str = "cancel";

#[derive(Deserialize)]
pub(super) struct Selected {
    node: String,
    id: ComputerId,
}

#[derive(Deserialize)]
pub(super) struct Job {
    node: String,
    job: u64,
}

/// A follower as the person reviewed it. A different boot means it changed since.
#[derive(Deserialize)]
pub(super) struct Follower {
    node: String,
    id: ComputerId,
    boot: u64,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(super) enum Action {
    Plan {
        items: Vec<Selected>,
    },
    Start {
        items: Vec<Selected>,
        #[serde(default)]
        restart_followers: bool,
        #[serde(default)]
        followers: Vec<Follower>,
    },
    Status {
        jobs: Vec<Job>,
        #[serde(default)]
        wait: u64,
    },
    Cancel {
        jobs: Vec<Job>,
    },
}

/// The draft each selected computer updates, by the machine that owns it.
struct Groups {
    reviews: BTreeMap<String, Review>,
    drafts: BTreeMap<String, BTreeSet<ComputerId>>,
    routes: Vec<(String, ComputerId, String)>,
}

pub(super) async fn apply(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Json(action): Json<Action>,
) -> Result<Json<Value>, Refusal> {
    dispatch(&state, &caller, action)
        .await
        .map(Json)
        .map_err(conflict)
}

async fn dispatch(state: &AppState, caller: &Caller, action: Action) -> Result<Value, String> {
    match action {
        Action::Plan { items } => plan(state, caller, items).await,
        Action::Start {
            items,
            restart_followers,
            followers,
        } => start(state, caller, items, restart_followers.then_some(followers)).await,
        Action::Status { jobs, wait } => status(state, caller, jobs, Some(wait)).await,
        Action::Cancel { jobs } => status(state, caller, jobs, None).await,
    }
}

async fn group(state: &AppState, caller: &Caller, items: Vec<Selected>) -> Result<Groups, String> {
    if items.is_empty() {
        return Err(NO_ITEMS.into());
    }
    let mut groups = Groups {
        reviews: BTreeMap::new(),
        drafts: BTreeMap::new(),
        routes: sync::routes(state)?,
    };
    for item in items {
        let review = inventory(state, caller, &mut groups.reviews, &item.node).await?;
        let computer = review
            .computers
            .iter()
            .find(|c| c.id == item.id)
            .ok_or(CHANGED)?;
        let mut node = item.node;
        let mut id = item.id;
        if computer.kind == ComputerKind::Linked {
            id = computer.template.ok_or(CHANGED)?;
            let template = review
                .templates
                .iter()
                .find(|t| t.id == id)
                .ok_or(CHANGED)?;
            match &template.source {
                TemplateSource::Mirror {
                    home_node,
                    home_template_id,
                    ..
                } => {
                    let route = (home_node.clone(), *home_template_id, node.clone());
                    if !groups.routes.contains(&route) {
                        return Err(CHANGED.into());
                    }
                    node = home_node.clone();
                    id = *home_template_id;
                }
                TemplateSource::Detached => return Err(DETACHED.into()),
                TemplateSource::Local => (),
            }
        }
        groups.drafts.entry(node).or_default().insert(id);
    }
    Ok(groups)
}

impl Groups {
    /// Each machine that runs followers of a draft in `node`'s group: the home and its mirrors.
    fn locations(&self, node: &str, ids: &BTreeSet<ComputerId>) -> BTreeSet<String> {
        let mut locations = BTreeSet::from([node.to_owned()]);
        for (home, id, to) in &self.routes {
            if home == node && ids.contains(id) {
                locations.insert(to.clone());
            }
        }
        locations
    }
}

/// `node`'s answer to `request`, or the reason it gave none.
async fn ask(state: &AppState, caller: &Caller, node: &str, request: Value) -> Value {
    let answer = async {
        Remote::connect(state, caller, node)
            .await?
            .post(PATH, request)
            .await
    };
    match answer.await {
        Ok(mut answer) => {
            answer["node"] = json!(node);
            answer
        }
        Err(error) => json!({"node":node,"error":error}),
    }
}

async fn plan(state: &AppState, caller: &Caller, items: Vec<Selected>) -> Result<Value, String> {
    let mut groups = group(state, caller, items).await?;
    let machines = join_all(groups.drafts.iter().map(|(node, ids)| {
        let request = json!({"protocol":PROTOCOL,"action":PLAN,"ids":ids});
        ask(state, caller, node, request)
    }))
    .await;
    let mut templates = BTreeMap::<String, BTreeSet<ComputerId>>::new();
    for (node, ids) in &groups.drafts {
        for location in groups.locations(node, ids) {
            templates.entry(location).or_default().extend(ids);
        }
    }
    let mut followers = Vec::new();
    let mut unavailable = Vec::new();
    for (location, ids) in templates {
        let review = match inventory(state, caller, &mut groups.reviews, &location).await {
            Ok(review) => review,
            Err(error) => {
                unavailable.push(json!({"node":location,"error":error}));
                continue;
            }
        };
        for c in &review.computers {
            if c.kind == ComputerKind::Linked
                && c.pinned.is_none()
                && c.template.is_some_and(|id| ids.contains(&id))
            {
                followers.push(json!({
                    "node":location,"id":c.id,"name":c.name,"template":c.template,
                    "boot":c.boot,"version":c.version,"running":c.running,
                }));
            }
        }
    }
    Ok(json!({"machines":machines,"followers":followers,"unavailable":unavailable}))
}

/// `followers` are the reviewed ones to restart, or `None` to restart none.
async fn start(
    state: &AppState,
    caller: &Caller,
    items: Vec<Selected>,
    followers: Option<Vec<Follower>>,
) -> Result<Value, String> {
    let groups = group(state, caller, items).await?;
    let machines = join_all(groups.drafts.iter().map(|(node, ids)| {
        let mut request = json!({
            "protocol":PROTOCOL,"action":START,"ids":ids,"restart_followers":followers.is_some(),
        });
        if let Some(followers) = &followers {
            let locations = groups.locations(node, ids);
            let reviewed = |f: &Follower| ReviewedFollower {
                id: f.id,
                boot: f.boot,
            };
            let mut mirrors = BTreeMap::<&str, Vec<ReviewedFollower>>::new();
            let mut local = Vec::new();
            for follower in followers.iter().filter(|f| locations.contains(&f.node)) {
                if &follower.node == node {
                    local.push(reviewed(follower));
                } else {
                    mirrors
                        .entry(&follower.node)
                        .or_default()
                        .push(reviewed(follower));
                }
            }
            request["followers"] = json!(local);
            request["mirrors"] = json!(mirrors);
        }
        ask(state, caller, node, request)
    }))
    .await;
    Ok(json!({"machines":machines}))
}

async fn inventory<'a>(
    state: &AppState,
    caller: &Caller,
    reviews: &'a mut BTreeMap<String, Review>,
    node: &str,
) -> Result<&'a Review, String> {
    if !reviews.contains_key(node) {
        reviews.insert(
            node.into(),
            Remote::connect(state, caller, node)
                .await?
                .read(EXPORTS)
                .await?,
        );
    }
    Ok(&reviews[node])
}

/// Reads or cancels every machine's job at once. Mirrors report what the sync worker last
/// saw, and the worker runs again right away.
async fn status(
    state: &AppState,
    caller: &Caller,
    jobs: Vec<Job>,
    wait: Option<u64>,
) -> Result<Value, String> {
    let machines = join_all(jobs.iter().map(|job| {
        let request = match wait {
            Some(wait) => json!({"protocol":PROTOCOL,"action":STATUS,"job":job.job,"wait":wait}),
            None => json!({"protocol":PROTOCOL,"action":CANCEL,"job":job.job}),
        };
        ask(state, caller, &job.node, request)
    }))
    .await;
    let finished = machines.iter().all(|m| m["finished"] == true);
    let mirrors = if finished {
        sync::wake(state)
    } else {
        Value::Null
    };
    Ok(json!({"machines":machines,"finished":finished,"mirrors":mirrors}))
}
