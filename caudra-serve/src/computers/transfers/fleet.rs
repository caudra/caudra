//! Group reviewed computer identities by the machine owning their writable draft.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::extract::State;
use axum::{Extension, Json};
use caudra_computer::registry::transfer::Review;
use caudra_storage::computers::{ComputerKind, TemplateSource};
use caudra_storage::id::ComputerId;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{AppState, CHANGED, Caller, EXPORTS, Refusal, Remote, conflict, sync};
use crate::computers::updates::{PATH, PROTOCOL};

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
    let (items, restart) = match action {
        Action::Plan { items } => (items, None),
        Action::Start {
            items,
            restart_followers,
        } => (items, Some(restart_followers)),
        Action::Status { jobs, wait } => return status(state, caller, jobs, Some(wait)).await,
        Action::Cancel { jobs } => return status(state, caller, jobs, None).await,
    };
    if items.is_empty() {
        return Err("Choose one or more computers to update.".into());
    }
    let routes = sync::routes(state)?;
    let mut reviews = BTreeMap::new();
    let mut groups = BTreeMap::<String, BTreeSet<ComputerId>>::new();
    for item in items {
        let review = inventory(state, caller, &mut reviews, &item.node).await?;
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
                } => {
                    if !routes.contains(&(home_node.clone(), *home_template_id, node.clone())) {
                        return Err(CHANGED.into());
                    }
                    node = home_node.clone();
                    id = *home_template_id;
                }
                TemplateSource::Detached => {
                    return Err("A detached mirror has no draft to update.".into());
                }
                TemplateSource::Local => (),
            }
        }
        groups.entry(node).or_default().insert(id);
    }
    let mut machines = Vec::new();
    let mut followers = Vec::new();
    for (node, ids) in groups {
        let review = inventory(state, caller, &mut reviews, &node).await?;
        let names = ids
            .iter()
            .map(|id| {
                review
                    .computers
                    .iter()
                    .find(|c| c.id == *id)
                    .map(|c| c.name.clone())
                    .ok_or(CHANGED)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut request = json!({"protocol":PROTOCOL,"action":"plan","names":names});
        if let Some(restart) = restart {
            request["action"] = json!("start");
            request["restart_followers"] = json!(restart);
        }
        let mut result = Remote::connect(state, caller, &node)
            .await?
            .post(PATH, request)
            .await?;
        result["node"] = json!(node);
        machines.push(result);
        let mut locations = BTreeSet::from([node.clone()]);
        for (home, id, to) in &routes {
            if home == &node && ids.contains(id) {
                locations.insert(to.clone());
            }
        }
        for location in locations {
            let Ok(review) = inventory(state, caller, &mut reviews, &location).await else {
                continue;
            };
            for c in &review.computers {
                if c.kind == ComputerKind::Linked
                    && c.pinned.is_none()
                    && c.template.is_some_and(|id| ids.contains(&id))
                {
                    followers.push(json!({"node":location,"id":c.id,"name":c.name,"template":c.template,"running":c.running,"boot":c.boot}));
                }
            }
        }
    }
    Ok(json!({"machines":machines,"followers":followers}))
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

async fn status(
    state: &AppState,
    caller: &Caller,
    jobs: Vec<Job>,
    wait: Option<u64>,
) -> Result<Value, String> {
    let mut machines = Vec::new();
    for job in jobs {
        let request = match wait {
            Some(wait) => json!({"protocol":PROTOCOL,"action":"status","job":job.job,"wait":wait}),
            None => json!({"protocol":PROTOCOL,"action":"cancel","job":job.job}),
        };
        let mut result = Remote::connect(state, caller, &job.node)
            .await?
            .post(PATH, request)
            .await?;
        result["node"] = json!(job.node);
        machines.push(result);
    }
    let finished = machines.iter().all(|m| m["finished"] == true);
    let mirrors = if finished {
        sync::run(state, sync::Action::Sync).await?["mirrors"].take()
    } else {
        Value::Null
    };
    Ok(json!({"machines":machines,"finished":finished,"mirrors":mirrors}))
}
