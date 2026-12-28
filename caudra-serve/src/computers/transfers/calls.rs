use std::collections::BTreeMap;
use std::sync::{Arc, Weak};

use caudra_agent::tools::native::computer::wire::{AgentRequest, TemplateMode};
use caudra_computer::registry::transfer::Review;
use caudra_storage::computers::ComputerKind;
use caudra_storage::spaces::Access;
use http::StatusCode;
use serde_json::{Value, json};

use super::plan::{Selected, TEMPLATE_KIND};
use super::{
    AppState, CHANGED, Caller, Choice, EXPORTS, Item, Mode, Outcome, Principal, Refusal, Remote,
    Start, UNKNOWN, begin, conflict,
};
use crate::computers::agent::update_wait;
use crate::computers::asker::{Asker, READ_SHARE};
use crate::computers::transfer::MIRRORS;
use crate::computers::{ComputerRefusal, ComputerService};
use crate::link::NodeView;
use crate::node::SELF_NODE;

const NEED_HUB: &str = "Start `caudra serve` on the hub to transfer computers.";
const PERSON_ONLY: &str = "Only a person can cancel transfers or stop mirroring a template.";
const NO_SESSION: &str = "A transfer needs a verified session or a command from the user.";
const SHARED_DRAFT: &str =
    "A template's draft is shared by every space, so only the user can copy it.";
const STOP_MIRROR: &str = "stop";
/// The hub, when it has neither a chosen name nor a host name.
const HUB_LABEL: &str = "the hub";
const TEMPLATE_MOVE: &str =
    "A template's home cannot move. Copy the template as a mirror or fork instead.";

pub(in crate::computers) async fn request(
    service: &ComputerService,
    request: AgentRequest,
    asker: &Asker,
) -> Result<Value, ComputerRefusal> {
    let state =
        service
            .hub
            .get()
            .and_then(Weak::upgrade)
            .ok_or_else(|| ComputerRefusal::Request {
                status: StatusCode::SERVICE_UNAVAILABLE,
                message: NEED_HUB.into(),
            })?;
    if !asker.user && asker.session.is_none() {
        return Err(ComputerRefusal::Request {
            status: StatusCode::FORBIDDEN,
            message: NO_SESSION.into(),
        });
    }
    dispatch(state, request, asker)
        .await
        .map_err(|Refusal(status, message)| ComputerRefusal::Request { status, message })
}

async fn dispatch(
    state: Arc<AppState>,
    request: AgentRequest,
    asker: &Asker,
) -> Result<Value, Refusal> {
    let session = asker.session.clone();
    let caller = Caller {
        principal: Some(Principal::Cli),
        same_origin: true,
        session: None,
    };
    let (job, wait_sec) = match request {
        AgentRequest::TransferPlan {
            names,
            to,
            mode,
            template_mode,
        } => {
            let choice = named(&state, &caller, names, to, mode, template_mode, asker).await?;
            return Ok(json!(choice.review(&state, &caller).await?.0));
        }
        AgentRequest::Transfer {
            names,
            to,
            mode,
            template_mode,
            plan,
            names_map,
            wait_sec,
        } => {
            let choice = named(&state, &caller, names, to, mode, template_mode, asker).await?;
            let plan = serde_json::from_value(plan).map_err(|_| conflict(CHANGED))?;
            let start = Start {
                choice,
                plan,
                names: names_map,
            };
            let job = begin(Arc::clone(&state), caller, start, session).await?;
            (job.job, wait_sec)
        }
        AgentRequest::TransferStatus { job, wait_sec } => {
            if session.is_some() && state.transfers.lookup(job)?.by != session {
                return Err(Refusal(StatusCode::NOT_FOUND, UNKNOWN.into()));
            }
            (job, wait_sec)
        }
        AgentRequest::TransferCancel { job } if session.is_none() => {
            let job = state.transfers.lookup(job)?;
            job.cancel.cancel();
            return Ok(json!(job));
        }
        AgentRequest::TemplateMirrors { name, remove } if session.is_none() => {
            let nodes = nodes(&state).await?;
            let (home, name) = source(&nodes, &name)?;
            let label = |id: &str| machine_label(&state, &nodes, id);
            let remote = Remote::connect(&state, &caller, &home)
                .await
                .map_err(conflict)?;
            let review: Review = remote.read(EXPORTS).await.map_err(conflict)?;
            let template = review
                .templates
                .iter()
                .find(|t| t.name == name)
                .ok_or_else(|| conflict(format!("No template named {name} on {}.", label(&home))))?
                .id;
            let mirrors = review
                .mirrors
                .get(&template)
                .ok_or_else(|| conflict(super::upgrade(&label(&home))))?;
            if let Some(node) = remove {
                let node = machine(&nodes, &node)?;
                if !mirrors.iter().any(|m| m.node == node) {
                    return Err(conflict(format!(
                        "{name} has no mirror on {}.",
                        label(&node)
                    )));
                }
                remote
                    .post(
                        MIRRORS,
                        json!({"action":STOP_MIRROR,"template":template,"node":node}),
                    )
                    .await
                    .map_err(conflict)?;
                let labels = BTreeMap::from([(node.clone(), label(&node))]);
                return Ok(json!({"template":template,"stopping":node,"labels":labels}));
            }
            let labels: BTreeMap<_, _> = mirrors
                .iter()
                .map(|m| (m.node.clone(), label(&m.node)))
                .collect();
            return Ok(json!({"template":template,"mirrors":mirrors,"labels":labels}));
        }
        _ => return Err(Refusal(StatusCode::FORBIDDEN, PERSON_ONLY.into())),
    };
    let mut result = state
        .transfers
        .wait(job, update_wait(wait_sec), None)
        .await?;
    if !result.items.iter().all(|item| told(asker, item)) {
        return Err(Refusal(StatusCode::NOT_FOUND, UNKNOWN.into()));
    }
    result.by = None;
    Ok(json!(result))
}

/// Whether `asker` may hear how `item` goes: it sees the computer, or the copy once the source is
/// gone. Every space shares a template, and what the plan skipped was told with it.
fn told(asker: &Asker, item: &Item) -> bool {
    match item.result {
        Some(Outcome::Skipped { .. }) => true,
        Some(Outcome::Copied { id } | Outcome::Moved { id }) if asker.sees(id) => true,
        _ => item.template || asker.sees(item.id),
    }
}

pub(super) async fn nodes(state: &AppState) -> Result<Vec<NodeView>, Refusal> {
    state
        .nodes
        .links()
        .map_err(|_| conflict(NEED_HUB))?
        .views()
        .await
        .map_err(|error| conflict(error.to_string()))
}

/// What people call machine `id`: its label, or the hub's name for the hub itself.
pub(super) async fn machine_name(state: &AppState, id: &str) -> String {
    machine_label(state, &nodes(state).await.unwrap_or_default(), id)
}

pub(super) fn machine_label(state: &AppState, nodes: &[NodeView], id: &str) -> String {
    if id == SELF_NODE {
        return state
            .hub_name
            .info()
            .name
            .unwrap_or_else(|| HUB_LABEL.into());
    }
    nodes
        .iter()
        .find(|n| n.id == id)
        .map_or_else(|| id.into(), |n| n.label.clone())
}

fn machine(nodes: &[NodeView], name: &str) -> Result<String, Refusal> {
    if name == SELF_NODE {
        return Ok(SELF_NODE.into());
    }
    NodeView::find(nodes, name).map_err(conflict)
}

fn source<'a>(nodes: &[NodeView], name: &'a str) -> Result<(String, &'a str), Refusal> {
    let (node, name) = name.split_once(':').unwrap_or((SELF_NODE, name));
    Ok((machine(nodes, node)?, name))
}

async fn named(
    state: &AppState,
    caller: &Caller,
    names: Vec<String>,
    to: String,
    mode: Mode,
    template_mode: Option<TemplateMode>,
    asker: &Asker,
) -> Result<Choice, Refusal> {
    if template_mode == Some(TemplateMode::Fork) && asker.walled()? {
        return Err(Refusal(StatusCode::FORBIDDEN, SHARED_DRAFT.into()));
    }
    let nodes = nodes(state).await?;
    let to = machine(&nodes, &to)?;
    let mut inventories = BTreeMap::<String, Review>::new();
    let mut items = Vec::with_capacity(names.len());
    for input in names {
        let (node, name) = source(&nodes, &input)?;
        if !inventories.contains_key(&node) {
            let remote = Remote::connect(state, caller, &node)
                .await
                .map_err(conflict)?;
            inventories.insert(node.clone(), remote.read(EXPORTS).await.map_err(conflict)?);
        }
        let review = &inventories[&node];
        let template = review.templates.iter().find(|t| t.name == name);
        let (id, kind) = if let Some(template) = template {
            if mode == Mode::Move {
                return Err(conflict(TEMPLATE_MOVE));
            }
            (template.id, Some(TEMPLATE_KIND.into()))
        } else {
            let unknown = || conflict(format!("No matching computer or template named {input}."));
            let computer = review
                .computers
                .iter()
                .find(|c| {
                    c.name == name && c.kind != ComputerKind::Draft && template_mode.is_none()
                })
                .ok_or_else(unknown)?;
            let outside = review.outside_general.contains(&computer.id);
            if asker
                .linked_access(computer.id, outside)?
                .ok_or_else(unknown)?
                > Access::Use
            {
                return Err(Refusal(StatusCode::FORBIDDEN, READ_SHARE.into()));
            }
            (computer.id, None)
        };
        items.push(Selected {
            node,
            id,
            kind,
            template_mode,
        });
    }
    Ok(Choice {
        items,
        to,
        mode,
        template_mode,
    })
}
