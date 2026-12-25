use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use caudra_agent::tools::native::computer::wire::{
    TemplateMode, TransferMode as Mode, TransferRoute as Route,
};
use caudra_computer::name::{self, MAX_NAME_CHARS};
use caudra_computer::registry::TRANSFER_PROTOCOL;
use caudra_computer::registry::transfer::{Candidate, ENROLLED, FirewallMapping, Review};
use caudra_storage::computers::{ComputerKind, MirrorStatus, TemplateSource};
use caudra_storage::id::ComputerId;
use http::StatusCode;
use serde::{Deserialize, Serialize};

use super::calls::{machine_label, nodes};
use super::{AppState, Caller, EXPORTS, Refusal, Remote, conflict, sync, upgrade};
use crate::node::SELF_NODE;

pub(super) const TEMPLATE_KIND: &str = "template";
const GIB: u64 = 1 << 30;
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
const NO_ITEMS: &str = "choose one or more computers";
const MISSING: &str = "the computer no longer exists";
const REPEATED: &str = "choose each computer only once";
const DISPOSABLE: &str = "Disposable computers and previews can't be moved or copied.";
const TEMPLATE: &str = "Choose Copy as new template to copy a draft.";
const MOVE_TEMPLATE: &str = "Templates can be copied, not moved.";
const LINKED: &str = "Wait for the template mirror to sync, or choose its home machine.";
const NO_VERSION: &str = "Publish a template version first.";
const BUSY: &str = "This computer is busy. Wait for it to finish, then review again.";
const NO_DISK: &str = "Caudra cannot find this computer's disk on its machine.";
const RENAME_UNPLANNED: &str = "choose a new name only for a computer in this plan";

#[derive(Deserialize)]
pub(super) struct Selected {
    pub node: String,
    pub id: ComputerId,
    pub kind: Option<String>,
    pub template_mode: Option<TemplateMode>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct MirrorPlan {
    pub home: String,
    pub template: ComputerId,
    pub name: String,
    pub versions: Vec<u32>,
    pub size_bytes: u64,
    pub existing: bool,
    pub explicit: bool,
}

#[derive(Deserialize)]
pub(super) struct Choice {
    pub items: Vec<Selected>,
    pub to: String,
    pub mode: Mode,
    pub template_mode: Option<TemplateMode>,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Planned {
    pub node: String,
    #[serde(flatten)]
    pub source: Candidate,
    /// How the copy gets its firewall on the target.
    pub target_firewall: FirewallMapping,
    pub proposed_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template_mode: Option<TemplateMode>,
    pub route: Route,
    /// The transfer stops the running source first.
    pub stops: bool,
    /// The source starts again afterwards, as a copy leaves it.
    pub restarts: bool,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Skipped {
    pub node: String,
    pub id: ComputerId,
    pub name: String,
    pub reason: String,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct Totals {
    node: String,
    arch: String,
    count: usize,
    /// About what the transfer sends: what the disks hold, not their capacity.
    send_bytes: u64,
    needed_bytes: u64,
    free_bytes: u64,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Plan {
    pub to: String,
    /// What people call each machine the plan names, by its ID.
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    pub mode: Mode,
    pub items: Vec<Planned>,
    pub mirrors: Vec<MirrorPlan>,
    pub skipped: Vec<Skipped>,
    target: Totals,
}

impl Plan {
    /// Free space and what a running computer's disks hold drift between reviews; whether
    /// the selection still fits shows in what is skipped.
    pub(super) fn same_as(&self, mut prior: Self) -> bool {
        prior.target.free_bytes = self.target.free_bytes;
        prior.labels.clone_from(&self.labels);
        prior.target.send_bytes = self.target.send_bytes;
        prior.target.needed_bytes = self.target.needed_bytes;
        for (before, now) in prior.items.iter_mut().zip(&self.items) {
            before.source.send_bytes = now.source.send_bytes;
        }
        *self == prior
    }

    pub(super) fn rename(
        &mut self,
        mut names: BTreeMap<ComputerId, String>,
        mut occupied: HashSet<String>,
    ) -> Result<(), Refusal> {
        let to = self.labels.get(&self.to).unwrap_or(&self.to).clone();
        for mirror in &mut self.mirrors {
            if !mirror.existing {
                if let Some(name) = names.remove(&mirror.template) {
                    mirror.name = name;
                }
                name::validate(&mirror.name).map_err(|e| conflict(e.to_string()))?;
                if !occupied.insert(mirror.name.clone()) {
                    return Err(conflict(format!(
                        "{} is already in use on {}",
                        mirror.name, to
                    )));
                }
            }
        }
        for item in &mut self.items {
            if let Some(name) = names.remove(&item.source.id) {
                item.proposed_name = name;
            }
            name::validate(&item.proposed_name)
                .map_err(|e| Refusal(StatusCode::BAD_REQUEST, e.to_string()))?;
            if !occupied.insert(item.proposed_name.clone()) {
                return Err(conflict(format!(
                    "{} is already in use on {}",
                    item.proposed_name, to
                )));
            }
        }
        if !names.is_empty() {
            return Err(conflict(RENAME_UNPLANNED));
        }
        Ok(())
    }
}

fn propose(name: &str, used: &mut HashSet<String>) -> String {
    let mut proposed = name.to_owned();
    let mut number = 2;
    while !used.insert(proposed.clone()) {
        let suffix = format!("-{number}");
        let prefix: String = name.chars().take(MAX_NAME_CHARS - suffix.len()).collect();
        proposed = format!("{}{}", prefix.trim_end_matches('-'), suffix);
        number += 1;
    }
    proposed
}

impl Choice {
    pub(super) async fn review(
        &self,
        state: &AppState,
        caller: &Caller,
    ) -> Result<(Plan, HashSet<String>), Refusal> {
        if self.items.is_empty() {
            return Err(Refusal(StatusCode::BAD_REQUEST, NO_ITEMS.into()));
        }
        let nodes = nodes(state).await.unwrap_or_default();
        let label = |id: &str| machine_label(state, &nodes, id);
        let to_label = label(&self.to);
        let links = state.nodes.links().ok();
        let spaces_in_use = match links {
            Some(links) => links.spaces().in_use().await,
            None => false,
        };
        let mut machines = HashMap::new();
        let mut blocked = HashMap::new();
        for id in self.items.iter().map(|item| &item.node).chain([&self.to]) {
            if machines.contains_key(id) {
                continue;
            }
            let response = async {
                let remote = Remote::connect(state, caller, id).await?;
                let review = remote.read::<Review>(EXPORTS).await?;
                Ok::<_, String>((remote.node, review))
            }
            .await;
            if response.is_ok()
                && let Some(links) = links
                && let Err(reason) = links.ready(id).await
            {
                blocked.insert(id.as_str(), reason);
            }
            machines.insert(id.clone(), response);
        }
        let hub = Remote::connect(state, caller, SELF_NODE)
            .await
            .ok()
            .map(|remote| remote.node);
        let target = &machines[&self.to];
        let occupied: HashSet<_> = target
            .as_ref()
            .map(|(_, review)| {
                review
                    .computers
                    .iter()
                    .map(|c| c.name.clone())
                    .chain(review.templates.iter().map(|t| t.name.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let mut used = occupied.clone();
        let mut seen = HashSet::new();
        let mut items = Vec::new();
        let mut skipped = Vec::new();
        let mut mirrors = Vec::new();
        let routes = sync::routes(state).map_err(conflict)?;
        for item in &self.items {
            let node = item.node.clone();
            let id = item.id;
            if !seen.insert((node.clone(), id)) {
                return Err(Refusal(StatusCode::BAD_REQUEST, REPEATED.into()));
            }
            let source = &machines[&node];
            let computer = source
                .as_ref()
                .ok()
                .and_then(|(_, r)| r.computers.iter().find(|c| c.id == id));
            let template = source
                .as_ref()
                .ok()
                .and_then(|(_, r)| r.templates.iter().find(|t| t.id == id));
            let explicit = item.kind.as_deref() == Some(TEMPLATE_KIND);
            let template_mode = explicit.then(|| {
                item.template_mode
                    .or(self.template_mode)
                    .unwrap_or(TemplateMode::Mirror)
            });
            let mirror = template_mode == Some(TemplateMode::Mirror);
            let ungoverned = [&node, &self.to]
                .into_iter()
                .find_map(|id| blocked.get(id.as_str()))
                .filter(|_| !explicit);
            let reason = match (source, target, computer) {
                (Err(error), _, _) | (_, Err(error), _) => Some(error.clone()),
                _ if explicit && template.is_none() => Some(MISSING.into()),
                _ if explicit && self.mode == Mode::Move => Some(MOVE_TEMPLATE.into()),
                (_, _, None) if !mirror => Some(MISSING.into()),
                (Ok((from, _)), Ok((to, _)), _) if node == self.to || Arc::ptr_eq(from, to) => {
                    Some(format!("already on {to_label}"))
                }
                (_, _, Some(c)) if c.kind == ComputerKind::Disposable => Some(DISPOSABLE.into()),
                (_, _, Some(c)) if c.kind == ComputerKind::Draft && !explicit => {
                    Some(TEMPLATE.into())
                }
                _ if ungoverned.is_some() => ungoverned.cloned(),
                (Ok((_, from)), _, _) if !spaces_in_use && from.outside_general.contains(&id) => {
                    Some(own_space(&label(&node)))
                }
                (_, _, Some(c)) if c.missing && !mirror => Some(NO_DISK.into()),
                (_, _, Some(c)) if c.enrolled && self.mode == Mode::Move => Some(ENROLLED.into()),
                (_, _, Some(c)) if c.busy && !mirror => Some(BUSY.into()),
                (_, _, Some(c)) if c.firewall.unconfirmed && !mirror => {
                    c.firewall.check().err().map(|e| e.to_string())
                }
                (Ok((_, from)), Ok((_, to)), _) if from.arch != to.arch => Some(format!(
                    "{} runs {}; this computer is {}. Choose an {} machine for this computer.",
                    to_label, to.arch, from.arch, from.arch
                )),
                (Ok((_, from)), Ok((_, to)), _)
                    if (explicit || computer.is_some_and(|c| c.kind == ComputerKind::Linked))
                        && (from.mirror_protocol != TRANSFER_PROTOCOL
                            || to.mirror_protocol != TRANSFER_PROTOCOL) =>
                {
                    Some(upgrade(&label(
                        if from.mirror_protocol != TRANSFER_PROTOCOL {
                            &node
                        } else {
                            &self.to
                        },
                    )))
                }
                (Ok((_, from)), Ok((_, to)), _)
                    if mirror || computer.is_some_and(|c| c.kind == ComputerKind::Linked) =>
                {
                    let requested = if mirror {
                        template.and_then(|t| t.current.map(|v| (t.id, v)))
                    } else {
                        computer.and_then(|c| c.template.zip(c.version))
                    };
                    match requested {
                        None => Some(NO_VERSION.into()),
                        Some((template, version))
                            if !ready_source(
                                state, caller, &routes, from, &node, template, version,
                            )
                            .await =>
                        {
                            Some(LINKED.into())
                        }
                        Some((template, version)) => {
                            let route = MirrorRoute {
                                from,
                                to,
                                node: &node,
                                target: &self.to,
                                target_label: &to_label,
                            };
                            plan_mirror(&mut mirrors, &mut used, &route, template, version, mirror)
                                .err()
                        }
                    }
                }
                _ => None,
            };
            if let Some(reason) = reason {
                let name = computer
                    .map(|c| &c.name)
                    .or_else(|| template.map(|t| &t.name))
                    .cloned()
                    .unwrap_or_else(|| id.to_string());
                skipped.push(Skipped {
                    node,
                    id,
                    name,
                    reason,
                });
            } else if !mirror && let Some(source) = computer {
                name::validate(&source.name).map_err(|e| conflict(e.to_string()))?;
                let proposed_name = propose(&source.name, &mut used);
                let route = match (&machines[&node], target, &hub) {
                    (Ok((from, _)), Ok((to, _)), Some(hub))
                        if !Arc::ptr_eq(from, hub) && !Arc::ptr_eq(to, hub) =>
                    {
                        Route::Relayed
                    }
                    _ => Route::Direct,
                };
                let copies = target
                    .as_ref()
                    .map(|(_, review)| review.hub_profiles.as_slice())
                    .unwrap_or_default();
                items.push(Planned {
                    node,
                    target_firewall: source.firewall.onto(&to_label, copies),
                    source: source.clone(),
                    proposed_name,
                    template_mode,
                    route,
                    stops: source.running,
                    restarts: source.running && self.mode == Mode::Copy,
                });
            }
        }
        let send_bytes = items
            .iter()
            .map(|item| item.source.send_bytes)
            .chain(mirrors.iter().map(|m| m.size_bytes))
            .fold(0u64, u64::saturating_add);
        // The target keeps what it received until the disks it installs from it are written.
        let needed_bytes = send_bytes.saturating_mul(2);
        let (arch, free_bytes) = target
            .as_ref()
            .map(|(_, r)| (r.arch.clone(), r.free_bytes.min(MAX_SAFE_INTEGER)))
            .unwrap_or_default();
        if needed_bytes > free_bytes {
            let reason = format!(
                "needs {} GiB, {to_label} has {} GiB free",
                needed_bytes.div_ceil(GIB),
                free_bytes / GIB
            );
            skipped.extend(items.drain(..).map(|p| Skipped {
                node: p.node,
                id: p.source.id,
                name: p.source.name,
                reason: reason.clone(),
            }));
            skipped.extend(mirrors.drain(..).filter(|m| m.explicit).map(|m| Skipped {
                node: m.home,
                id: m.template,
                name: m.name,
                reason: reason.clone(),
            }));
        }
        let target = Totals {
            node: self.to.clone(),
            arch,
            count: items.len() + mirrors.iter().filter(|m| m.explicit).count(),
            send_bytes,
            needed_bytes,
            free_bytes,
        };
        let labels = items
            .iter()
            .map(|item| &item.node)
            .chain(skipped.iter().map(|skip| &skip.node))
            .chain(mirrors.iter().map(|mirror| &mirror.home))
            .chain([&self.to])
            .map(|id| (id.clone(), label(id)))
            .collect();
        Ok((
            Plan {
                to: self.to.clone(),
                labels,
                mode: self.mode,
                items,
                mirrors,
                skipped,
                target,
            },
            occupied,
        ))
    }
}

async fn ready_source(
    state: &AppState,
    caller: &Caller,
    routes: &[(String, ComputerId, String)],
    from: &Review,
    node: &str,
    template: ComputerId,
    version: u32,
) -> bool {
    let Some(series) = from.templates.iter().find(|t| t.id == template) else {
        return false;
    };
    let TemplateSource::Mirror {
        home_node,
        home_template_id,
        ..
    } = &series.source
    else {
        return series.source == TemplateSource::Local;
    };
    if *home_template_id != template
        || !routes
            .iter()
            .any(|(home, id, to)| home == home_node && *id == template && to == node)
    {
        return false;
    }
    let Ok(home) = Remote::connect(state, caller, home_node).await else {
        return false;
    };
    let Ok(review) = home.read::<Review>(EXPORTS).await else {
        return false;
    };
    review.mirrors.get(&template).is_some_and(|mirrors| {
        mirrors.iter().any(|m| {
            m.node == node
                && !m.stopping
                && m.status == MirrorStatus::Synced
                && m.versions.contains(&version)
        })
    }) && review
        .versions
        .iter()
        .any(|s| s.template == template && s.version == version)
}

/// The machine a template version comes from and the one it goes to.
struct MirrorRoute<'a> {
    from: &'a Review,
    to: &'a Review,
    node: &'a str,
    target: &'a str,
    target_label: &'a str,
}

/// Why a computer stays on `machine`, whose spaces no other machine has.
fn own_space(machine: &str) -> String {
    format!(
        "This computer belongs to a space that only {machine} knows. Move it to General on {machine} first."
    )
}

/// The same id on both machines keeps linked computers on their template, so a copy there that
/// no longer mirrors this one has to go before the template can be mirrored there again.
pub(crate) fn detached_there(name: &str, machine: &str) -> String {
    format!(
        "{machine} keeps a detached mirror of {name} that no longer syncs, so it can't take {name} from here. To replace it, make it independent on {machine}, retire its versions, then remove it."
    )
}

pub(crate) fn independent_there(name: &str, machine: &str) -> String {
    format!(
        "{machine} has its own template {name}, made independent from this one, so it can't take {name} from here. To replace it, retire its versions on {machine}, then remove it."
    )
}

fn plan_mirror(
    plans: &mut Vec<MirrorPlan>,
    used: &mut HashSet<String>,
    route: &MirrorRoute<'_>,
    id: ComputerId,
    version: u32,
    explicit: bool,
) -> Result<(), String> {
    let MirrorRoute {
        from,
        to,
        node,
        target,
        target_label,
    } = *route;
    let template = from.templates.iter().find(|t| t.id == id).ok_or(LINKED)?;
    let home = match &template.source {
        TemplateSource::Local => node,
        TemplateSource::Mirror { home_node, .. } if !explicit => home_node,
        _ => return Err(LINKED.into()),
    };
    let source = from
        .versions
        .iter()
        .find(|s| s.template == id && s.version == version)
        .ok_or(NO_VERSION)?;
    let existing = to.templates.iter().find(|t| t.id == id);
    let held = to
        .versions
        .iter()
        .any(|s| s.template == id && s.version == version && s.digest == source.digest);
    if target == home {
        return if held { Ok(()) } else { Err(LINKED.into()) };
    }
    if let Some(t) = existing {
        match &t.source {
            TemplateSource::Mirror { home_node, .. } if home_node == home => (),
            TemplateSource::Mirror { .. } => return Err(LINKED.into()),
            TemplateSource::Detached => return Err(detached_there(&t.name, target_label)),
            TemplateSource::Local => return Err(independent_there(&t.name, target_label)),
        }
    }
    if held && !explicit {
        return Ok(());
    }
    let index = plans
        .iter()
        .position(|m| m.template == id && m.home == home)
        .unwrap_or_else(|| {
            let name = existing.map_or_else(|| propose(&template.name, used), |t| t.name.clone());
            plans.push(MirrorPlan {
                template: id,
                name,
                home: home.into(),
                versions: Vec::new(),
                size_bytes: 0,
                existing: existing.is_some(),
                explicit,
            });
            plans.len() - 1
        });
    let plan = &mut plans[index];
    plan.explicit |= explicit;
    if !held && !plan.versions.contains(&version) {
        plan.versions.push(version);
        plan.versions.sort_unstable();
        plan.size_bytes = plan.size_bytes.saturating_add(source.size_bytes);
    }
    Ok(())
}
