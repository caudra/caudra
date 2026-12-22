use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use caudra_computer::name::{self, MAX_NAME_CHARS};
use caudra_computer::registry::transfer::{Candidate, Review};
use caudra_storage::computers::ComputerKind;
use caudra_storage::id::ComputerId;
use http::StatusCode;
use serde::{Deserialize, Serialize};

use super::{AppState, Caller, EXPORTS, Refusal, Remote, conflict};

const GIB: u64 = 1 << 30;
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
const NO_ITEMS: &str = "choose one or more computers";
const MISSING: &str = "the computer no longer exists";
const REPEATED: &str = "choose each computer only once";
const TEMPORARY: &str = "temporary";
const TEMPLATE: &str = "transferring templates and drafts is not supported yet";
const LINKED: &str = "transferring computers linked to a template is not supported yet";
const BUSY: &str = "this computer is busy or missing its disk";

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Mode {
    Move,
    Copy,
}

#[derive(Deserialize)]
struct Selected {
    node: String,
    id: ComputerId,
}

#[derive(Deserialize)]
pub(super) struct Choice {
    items: Vec<Selected>,
    to: String,
    mode: Mode,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Planned {
    pub node: String,
    #[serde(flatten)]
    pub source: Candidate,
    pub proposed_name: String,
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
    size_bytes: u64,
    needed_bytes: u64,
    free_bytes: u64,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Plan {
    pub to: String,
    pub mode: Mode,
    pub items: Vec<Planned>,
    pub skipped: Vec<Skipped>,
    target: Totals,
}

impl Plan {
    pub(super) fn same_as(&self, mut prior: Self) -> bool {
        // Free space fluctuates; whether the selection still fits is reflected in skipped.
        prior.target.free_bytes = self.target.free_bytes;
        *self == prior
    }

    pub(super) fn rename(
        &mut self,
        mut names: BTreeMap<ComputerId, String>,
        mut occupied: HashSet<String>,
    ) -> Result<(), Refusal> {
        for item in &mut self.items {
            if let Some(name) = names.remove(&item.source.id) {
                item.proposed_name = name;
            }
            name::validate(&item.proposed_name)
                .map_err(|e| Refusal(StatusCode::BAD_REQUEST, e.to_string()))?;
            if !occupied.insert(item.proposed_name.clone()) {
                return Err(conflict(format!(
                    "{} is already in use on {}",
                    item.proposed_name, self.to
                )));
            }
        }
        if !names.is_empty() {
            return Err(conflict(
                "choose a new name only for a computer in this plan",
            ));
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
        let mut machines = HashMap::new();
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
            machines.insert(id.clone(), response);
        }
        let target = &machines[&self.to];
        let occupied: HashSet<_> = target
            .as_ref()
            .map(|(_, review)| review.computers.iter().map(|c| c.name.clone()).collect())
            .unwrap_or_default();
        let mut used = occupied.clone();
        let mut seen = HashSet::new();
        let mut items = Vec::new();
        let mut skipped = Vec::new();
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
            let reason = match (source, target, computer) {
                (Err(error), _, _) | (_, Err(error), _) => Some(error.clone()),
                (_, _, None) if template.is_some() => Some(TEMPLATE.into()),
                (_, _, None) => Some(MISSING.into()),
                (Ok((from, _)), Ok((to, _)), _) if node == self.to || Arc::ptr_eq(from, to) => {
                    Some(format!("already on {}", self.to))
                }
                (_, _, Some(c)) if c.kind == ComputerKind::Disposable => Some(TEMPORARY.into()),
                (_, _, Some(c)) if c.kind == ComputerKind::Draft => Some(TEMPLATE.into()),
                (_, _, Some(c)) if c.kind == ComputerKind::Linked => Some(LINKED.into()),
                (_, _, Some(c)) if c.busy => Some(BUSY.into()),
                (Ok((_, from)), Ok((_, to)), _) if from.arch != to.arch => Some(format!(
                    "{} runs {}; this computer is {}",
                    self.to, to.arch, from.arch
                )),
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
            } else if let Some(source) = computer {
                name::validate(&source.name).map_err(|e| conflict(e.to_string()))?;
                let proposed_name = propose(&source.name, &mut used);
                items.push(Planned {
                    node,
                    source: source.clone(),
                    proposed_name,
                });
            }
        }
        let size_bytes = items
            .iter()
            .fold(0u64, |sum, item| sum.saturating_add(item.source.size_bytes));
        // Before capturing we know logical capacity, not how small the archive will compress.
        let needed_bytes = size_bytes.saturating_mul(2);
        let (arch, free_bytes) = target
            .as_ref()
            .map(|(_, r)| (r.arch.clone(), r.free_bytes.min(MAX_SAFE_INTEGER)))
            .unwrap_or_default();
        let target = Totals {
            node: self.to.clone(),
            arch,
            count: items.len(),
            size_bytes,
            needed_bytes,
            free_bytes,
        };
        if needed_bytes > free_bytes {
            let reason = format!(
                "needs {} GiB, {} has {} GiB free",
                needed_bytes.div_ceil(GIB),
                self.to,
                free_bytes / GIB
            );
            skipped.extend(items.drain(..).map(|p| Skipped {
                node: p.node,
                id: p.source.id,
                name: p.source.name,
                reason: reason.clone(),
            }));
        }
        Ok((
            Plan {
                to: self.to.clone(),
                mode: self.mode,
                items,
                skipped,
                target,
            },
            occupied,
        ))
    }
}
