use std::collections::BTreeMap;
use std::io::{self, IsTerminal};
use std::process::ExitCode;
use std::slice;

use caudra_agent::tools::native::computer::ComputerReach;
use caudra_agent::tools::native::computer::wire::{
    AgentReply, AgentRequest, TemplateMode, TransferMode, TransferReview, TransferRoute,
};
use caudra_serve::computer_reach;
use caudra_storage::StateDir;
use caudra_storage::computers::{Mirror, MirrorStatus};
use caudra_storage::id::ComputerId;
use color_eyre::Result;
use color_eyre::eyre::{Context, bail};
use indicatif::HumanBytes;
use serde::Deserialize;
use serde_json::Value;
use tokio::runtime::Builder;
use tokio::signal::unix::{SignalKind, signal};

use super::linked;
use super::local::{INTERRUPTED_EXIT, confirm};
use crate::cli::{ComputerAction, TemplateCommand};

const HUB: &str = "self";
const NO_TTY: &str = "Review the plan in a terminal or pass --yes to approve it.";
const QUESTION: &str = "Continue? [y/N] ";
const WAIT_SEC: u64 = 1;
const SINGLE_SOURCE: &str = "--name requires a single source";

pub(super) struct Selection<'a> {
    names: &'a [String],
    to: &'a str,
    mode: TransferMode,
    template_mode: Option<TemplateMode>,
    rename: Option<&'a str>,
    yes: bool,
    json: bool,
}

pub(super) enum Command<'a> {
    Send(Selection<'a>),
    Mirrors {
        name: &'a str,
        remove: Option<&'a str>,
        yes: bool,
        json: bool,
    },
}

impl<'a> Command<'a> {
    pub(super) fn from_action(action: &'a ComputerAction) -> Option<Self> {
        Some(match action {
            ComputerAction::Move(args) => Self::Send(Selection {
                names: &args.names,
                to: &args.to,
                mode: TransferMode::Move,
                template_mode: None,
                rename: None,
                yes: args.yes,
                json: args.json,
            }),
            ComputerAction::Copy {
                transfer,
                name,
                fork,
            } => Self::Send(Selection {
                names: &transfer.names,
                to: &transfer.to,
                mode: TransferMode::Copy,
                template_mode: fork.then_some(TemplateMode::Fork),
                rename: name.as_deref(),
                yes: transfer.yes,
                json: transfer.json,
            }),
            ComputerAction::Template {
                action:
                    TemplateCommand::Copy {
                        name,
                        to,
                        fork,
                        yes,
                    },
                json,
            } => Self::Send(Selection {
                names: slice::from_ref(name),
                to,
                mode: TransferMode::Copy,
                template_mode: Some(if *fork {
                    TemplateMode::Fork
                } else {
                    TemplateMode::Mirror
                }),
                rename: None,
                yes: *yes,
                json: *json,
            }),
            ComputerAction::Template {
                action: TemplateCommand::Mirrors { name, remove, yes },
                json,
            } => Self::Mirrors {
                name,
                remove: remove.as_deref(),
                yes: *yes,
                json: *json,
            },
            _ => return None,
        })
    }

    pub(super) fn run(self, node: Option<&str>) -> Result<ExitCode> {
        let reach = computer_reach(StateDir::resolve().context("resolve state directory")?);
        Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(self.execute(node, reach.as_ref()))
    }

    async fn execute(self, node: Option<&str>, reach: &dyn ComputerReach) -> Result<ExitCode> {
        let qualified = |name: &str| match node {
            Some(node) if !name.contains(':') => format!("{node}:{name}"),
            _ => name.to_owned(),
        };
        let Selection {
            names,
            to,
            mode,
            template_mode,
            rename,
            yes,
            json,
        } = match self {
            Self::Send(send) => send,
            Self::Mirrors {
                name,
                remove,
                yes,
                json,
            } => {
                return mirrors(reach, qualified(name), remove, yes, json).await;
            }
        };
        if rename.is_some() && names.len() != 1 {
            bail!(SINGLE_SOURCE);
        }
        let names: Vec<_> = names.iter().map(|name| qualified(name)).collect();
        let plan = ask(
            reach,
            AgentRequest::TransferPlan {
                names: names.clone(),
                to: to.into(),
                mode,
                template_mode,
            },
        )
        .await?;
        let review: TransferReview = serde_json::from_value(plan.clone())?;
        let mut names_map = BTreeMap::new();
        if let Some(rename) = rename
            && let Some(id) = review.items.first().map(|c| c.id).or_else(|| {
                review
                    .mirrors
                    .iter()
                    .find(|m| m.explicit)
                    .map(|m| m.template)
            })
        {
            names_map.insert(id, rename.to_owned());
        }
        show_plan(&review, &names_map);
        if review.items.is_empty() && review.mirrors.is_empty() {
            if json {
                println!("{plan}");
            }
            return Ok(ExitCode::FAILURE);
        }
        if !approved(yes)? {
            return Ok(ExitCode::FAILURE);
        }
        let mut interrupt = signal(SignalKind::interrupt()).context("watch for Ctrl-C")?;
        let mut reply = ask(
            reach,
            AgentRequest::Transfer {
                names,
                to: to.into(),
                mode,
                template_mode,
                plan,
                names_map,
                wait_sec: Some(0),
            },
        )
        .await?;
        let mut cancelled = false;
        let mut shown = BTreeMap::new();
        loop {
            let status: Status = serde_json::from_value(reply.clone())?;
            if status.done {
                if json {
                    println!("{reply}");
                } else {
                    for item in &status.items {
                        println!("{}", result_text(item, &review));
                    }
                }
                return Ok(exit_code(&status.items, cancelled));
            }
            for item in &status.items {
                if item.result.is_some() {
                    continue;
                }
                let phase = item.phase.replace('_', " ");
                let text = match item.bytes.zip(item.total) {
                    Some((bytes, total)) => {
                        format!("{phase} {} of {}", HumanBytes(bytes), HumanBytes(total))
                    }
                    None => phase,
                };
                if shown.insert(item.id, text.clone()).as_ref() != Some(&text) {
                    eprintln!("{}:{}: {text}", review.label(&item.node), item.name);
                }
            }
            if let Some(reason) = status.recovering {
                eprintln!("Recovering: {reason}");
            }
            let job = status.job;
            reply = tokio::select! {
                biased;
                _ = interrupt.recv(), if !cancelled => {
                    cancelled = true;
                    eprintln!("Cancelling transfer...");
                    ask(reach, AgentRequest::TransferCancel { job }).await?
                }
                answer = ask(reach, AgentRequest::TransferStatus { job, wait_sec: Some(WAIT_SEC) }) => answer?,
            };
        }
    }
}

async fn mirrors(
    reach: &dyn ComputerReach,
    name: String,
    remove: Option<&str>,
    yes: bool,
    json: bool,
) -> Result<ExitCode> {
    if let Some(node) = remove {
        eprintln!("Stop syncing {name} to {node}. Its copy stays on {node}.");
        if !approved(yes)? {
            return Ok(ExitCode::FAILURE);
        }
    }
    let answer = ask(
        reach,
        AgentRequest::TemplateMirrors {
            name,
            remove: remove.map(str::to_owned),
        },
    )
    .await?;
    let labels: BTreeMap<String, String> =
        serde_json::from_value(answer["labels"].clone()).unwrap_or_default();
    if json {
        println!("{answer}");
    } else if let Some(node) = answer["stopping"].as_str() {
        println!(
            "Stopping sync to {}.",
            labels.get(node).map_or(node, String::as_str)
        );
    } else {
        let mirrors: Vec<Mirror> = serde_json::from_value(answer["mirrors"].clone())?;
        if mirrors.is_empty() {
            println!("No mirrors.");
        }
        for mirror in mirrors {
            let node = labels.get(&mirror.node).unwrap_or(&mirror.node);
            println!("{node}: {}", mirror_text(&mirror));
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn approved(yes: bool) -> Result<bool> {
    if yes {
        return Ok(true);
    }
    if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
        bail!(NO_TTY);
    }
    confirm(QUESTION)
}

async fn ask(reach: &dyn ComputerReach, request: AgentRequest) -> Result<Value> {
    match reach.call(linked::call(HUB.into(), request)).await {
        AgentReply::Ok(answer) => Ok(answer),
        AgentReply::Error(message) => bail!(message),
    }
}

fn show_plan(plan: &TransferReview, renames: &BTreeMap<ComputerId, String>) {
    let mode = match plan.mode {
        TransferMode::Move => "Move",
        TransferMode::Copy => "Copy",
    };
    let to = plan.label(&plan.to);
    eprintln!(
        "{mode} to {to}: about {} to send, needs up to {}, {} free.",
        HumanBytes(plan.target.send_bytes),
        HumanBytes(plan.target.needed_bytes),
        HumanBytes(plan.target.free_bytes)
    );
    for item in &plan.items {
        let target = renames.get(&item.id).unwrap_or(&item.proposed_name);
        let stop = match (item.running, item.restarts) {
            (true, true) => format!(" (stops while it's copied, then runs again here and on {to})"),
            (true, false) => format!(" (stops here, then starts on {to})"),
            _ => String::new(),
        };
        let fork = if item.template_mode.is_some() {
            " as a new template"
        } else {
            ""
        };
        let relayed = if item.route == Some(TransferRoute::Relayed) {
            " (relayed through the hub)"
        } else {
            ""
        };
        eprintln!(
            "  {}:{} -> {target}{fork}{stop}{relayed}",
            plan.label(&item.node),
            item.name
        );
        if let Some(firewall) = &item.target_firewall {
            if let Some(profile) = firewall.follows_hub_profile() {
                eprintln!("    Follows hub profile {profile} on {to}.");
            }
            if let Some(reason) = &firewall.reason {
                eprintln!("    {reason}");
            }
        }
    }
    if plan.mode == TransferMode::Move && !plan.items.is_empty() {
        eprintln!("Each successful move removes the original.");
    }
    for mirror in &plan.mirrors {
        let name = renames.get(&mirror.template).unwrap_or(&mirror.name);
        let home = plan.label(&mirror.home);
        if mirror.versions.is_empty() {
            eprintln!("  {to} already mirrors {name} from {home} and has every version.");
            continue;
        }
        let versions = mirror
            .versions
            .iter()
            .map(|version| format!("v{version}"))
            .collect::<Vec<_>>()
            .join(", ");
        eprintln!(
            "  Mirror {name} from {home}: {versions}, {}. Future versions sync automatically.",
            HumanBytes(mirror.size_bytes)
        );
    }
    for skip in &plan.skipped {
        eprintln!(
            "  Skipping {}:{}: {}",
            plan.label(&skip.node),
            skip.name,
            skip.reason
        );
    }
}

fn mirror_text(mirror: &Mirror) -> String {
    let version = mirror
        .synced
        .map_or_else(|| "no version".to_owned(), |v| format!("v{v}"));
    let state = match &mirror.status {
        _ if mirror.stopping => "stopping".to_owned(),
        MirrorStatus::Synced => "synced".to_owned(),
        MirrorStatus::Syncing => "syncing".to_owned(),
        MirrorStatus::Offline => "offline".to_owned(),
        MirrorStatus::Failed { error } => format!("failed: {error}"),
    };
    format!("{version}, {state}")
}

#[derive(Deserialize)]
struct Status {
    job: ComputerId,
    done: bool,
    items: Vec<Item>,
    recovering: Option<String>,
}
#[derive(Deserialize)]
struct Item {
    id: ComputerId,
    node: String,
    name: String,
    proposed_name: String,
    phase: String,
    bytes: Option<u64>,
    total: Option<u64>,
    result: Option<Outcome>,
}
#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Outcome {
    Copied,
    Moved,
    Skipped { reason: String },
    Failed { error: String },
    Cancelled,
}

fn result_text(item: &Item, plan: &TransferReview) -> String {
    let src = format!("{}:{}", plan.label(&item.node), item.name);
    let to = plan.label(&plan.to);
    let dest = &item.proposed_name;
    match &item.result {
        Some(Outcome::Copied) => format!("Copied {src} to {to}:{dest}."),
        Some(Outcome::Moved) => format!("Moved {src} to {to}:{dest}."),
        Some(Outcome::Skipped { reason }) => format!("Skipped {src}: {reason}"),
        Some(Outcome::Failed { error }) => format!("Failed to transfer {src}: {error}"),
        Some(Outcome::Cancelled) => format!("Cancelled {src}."),
        None => format!("No result for {src}."),
    }
}

fn exit_code(items: &[Item], cancelled: bool) -> ExitCode {
    if cancelled
        || items
            .iter()
            .any(|i| matches!(i.result, Some(Outcome::Cancelled)))
    {
        ExitCode::from(INTERRUPTED_EXIT)
    } else if items
        .iter()
        .any(|i| !matches!(i.result, Some(Outcome::Moved | Outcome::Copied)))
    {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use super::{INTERRUPTED_EXIT, Item, exit_code, result_text};
    use caudra_storage::id::ComputerId;
    use serde_json::{Value, json};
    use std::process::ExitCode;
    use test_case::test_case;

    const TARGET: &str = "node_1hbntvdmyy8kz5dt0sgnhkydxe";

    #[test_case(json!({"status":"moved","id":ComputerId::generate()}),"Moved hub:dev to lab:second.",ExitCode::SUCCESS ; "moved")]
    #[test_case(json!({"status":"copied","id":ComputerId::generate()}),"Copied hub:dev to lab:second.",ExitCode::SUCCESS ; "copied")]
    #[test_case(json!({"status":"failed","error":"offline"}),"Failed to transfer hub:dev: offline",ExitCode::FAILURE ; "failed")]
    #[test_case(json!({"status":"skipped","reason":"busy"}),"Skipped hub:dev: busy",ExitCode::FAILURE ; "skipped")]
    #[test_case(json!({"status":"cancelled"}),"Cancelled hub:dev.",ExitCode::from(INTERRUPTED_EXIT) ; "cancelled")]
    fn transfer_result(result: Value, text: &str, code: ExitCode) {
        let item: Item = serde_json::from_value(json!({
            "id": ComputerId::generate(), "node": "self", "name": "dev",
            "proposed_name": "second", "phase": "preparing", "result": result,
        }))
        .unwrap();
        let plan = serde_json::from_value(json!({
            "to": TARGET, "labels": {"self": "hub", TARGET: "lab"}, "mode": "move",
            "items": [], "mirrors": [], "skipped": [],
            "target": {"needed_bytes": 0, "free_bytes": 0},
        }))
        .unwrap();
        assert_eq!(result_text(&item, &plan), text);
        assert_eq!(exit_code(&[item], false), code);
    }
}
