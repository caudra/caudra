//! `caudra computer update`: upgrades the packages of computers and the Caudra node inside them,
//! here or on a linked machine, and prints how each one went.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::ExitCode;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use caudra_agent::tools::native::computer::ComputerReach;
use caudra_agent::tools::native::computer::wire::{AgentReply, AgentRequest};
use caudra_computer::backend::Cancel;
use caudra_computer::microsandbox::node::{BuildPin, GuestTarget, release};
use caudra_computer::registry::{
    Computers, NodeBuild, NodeUpdate, NodeUpdateResult, RestartOutcome, UpdatePhase,
    UpdateProgress, UpdateReport, UpdateResult, UpdateSkip, UpdateTarget,
};
use caudra_computer::runtime::home;
use caudra_storage::id::ComputerId;
use color_eyre::Result;
use color_eyre::eyre::{Context, OptionExt, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::runtime::Runtime;
use tokio::signal::unix::{SignalKind, signal};
use tokio::time::{MissedTickBehavior, interval};

use super::linked;
use super::local::{INTERRUPTED_EXIT, ProgressLine};

const PROTOCOL: u32 = 1;
const POLL: Duration = Duration::from_secs(1);
const UNREADABLE: &str = "the linked machine's answer about the update is unreadable";
const NOTHING_TO_UPDATE: &str = "Nothing to update.";
const CANCELLING: &str = "Cancelling the update. Computers it started are stopped again…";
const DOWNLOAD_HINT: &str = "Run `caudra computer update --download-node` on the machine that runs these computers to download the Caudra build they need.";
const NEED_DIGEST: &str = "Pass the archive's trusted SHA-256 digest with --sha256.";

pub(super) fn stage_node(
    archive: &Path,
    digest: Option<[u8; 32]>,
    json: bool,
    target: Option<(&Runtime, &Computers, ComputerId, Option<u64>)>,
) -> Result<ExitCode> {
    let pin = BuildPin::for_local_hub(GuestTarget::native()?, digest.ok_or_eyre(NEED_DIGEST)?)?;
    let verified = pin.stage_file(&home::resolve()?, archive)?;
    let asset = pin.asset_name();
    let sha256 = verified.archive_sha256();
    if let Some((runtime, computers, id, Some(revision))) = target {
        runtime.block_on(computers.restart_local_node(id, revision, &verified))?;
        if json {
            println!(
                "{}",
                json!({"asset":asset, "sha256":sha256, "computer":id, "installation_verified":true, "restart_requested":true})
            );
        } else {
            println!(
                "Verified {asset} on {id}. The local hub will reconnect the node. The computer stayed running."
            );
        }
    } else if let Some((runtime, computers, id, None)) = target {
        runtime.block_on(computers.stage_local_node(id, None, &verified))?;
        if json {
            println!(
                "{}",
                json!({"asset":asset, "sha256":sha256, "staged":true, "computer":id, "next_start":true})
            );
        } else {
            println!(
                "Staged {asset} ({sha256}) for {id}. Caudra will check and install it at the next normal start."
            );
        }
    } else if json {
        println!("{}", json!({"asset":asset, "sha256":sha256, "staged":true}));
    } else {
        println!("Verified and cached {asset} ({sha256}). No computers changed.");
    }
    Ok(ExitCode::SUCCESS)
}

/// Downloads the build this Caudra's nodes need, once `--download-node` asks for it.
pub(super) async fn download_node(json: bool) -> Result<ExitCode> {
    let home = home::resolve()?;
    let url = release::download_url()?;
    eprintln!("Downloading {url}");
    let archive = {
        let line = ProgressLine::start();
        release::download(home, &|progress| line.show(&progress)).await?
    };
    let sha256 = archive.archive_sha256();
    if json {
        println!("{}", json!({"url": url, "sha256": sha256, "staged": true}));
    } else {
        println!(
            "Verified and cached Caudra for Linux ({sha256}). No computers changed. Run `caudra computer update` to install it."
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// How one computer's update went, as the server reports it.
#[derive(Serialize, Deserialize)]
struct Item {
    target: UpdateTarget,
    #[serde(default)]
    progress: Option<UpdateProgress>,
    result: Option<UpdateResult>,
    #[serde(default)]
    warning: Option<String>,
    #[serde(default)]
    restarted: Vec<Restarted>,
}

#[derive(Serialize, Deserialize)]
struct Restarted {
    name: String,
    error: Option<String>,
}

/// How the update of the Caudra node inside one computer went.
#[derive(Serialize, Deserialize)]
struct NodeItem {
    target: NodeUpdate,
    result: Option<NodeUpdateResult>,
}

/// How everything went, as `--json` prints it.
#[derive(Serialize, Deserialize)]
struct Outcome {
    items: Vec<Item>,
    #[serde(default)]
    nodes: Vec<NodeItem>,
    skipped: Vec<UpdateSkip>,
}

#[derive(Deserialize)]
struct Status {
    job: u64,
    finished: bool,
    #[serde(flatten)]
    outcome: Outcome,
}

/// The computers to update, every one when `names` is `None`, with the job's options.
pub(super) struct Update {
    names: Option<Vec<String>>,
    restart_followers: bool,
    json: bool,
}

/// Prints each phase a computer enters, once.
#[derive(Default)]
struct Phases(Mutex<BTreeMap<String, UpdatePhase>>);

impl Phases {
    fn show(&self, name: &str, phase: UpdatePhase) {
        let mut shown = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if shown.insert(name.to_owned(), phase) != Some(phase) {
            eprintln!("{name}: {}…", phase_text(phase));
        }
    }
}

impl Update {
    /// Updates computers `names`, or every computer when there are none.
    pub(super) fn new(names: Vec<String>, restart_followers: bool, json: bool) -> Self {
        Self {
            names: (!names.is_empty()).then_some(names),
            restart_followers,
            json,
        }
    }

    /// Updates this machine's computers.
    pub(super) async fn local(self, computers: &Computers) -> Result<ExitCode> {
        let plan = computers.plan_update(self.names.as_deref()).await?;
        announce(&plan.skipped);
        if plan.targets.is_empty() && plan.nodes.is_empty() {
            eprintln!("{NOTHING_TO_UPDATE}");
            return Ok(ExitCode::SUCCESS);
        }
        let phases = Phases::default();
        let warnings = Mutex::new(vec![None; plan.targets.len()]);
        let report = |index: usize, report| match report {
            UpdateReport::Progress(progress) => {
                phases.show(&plan.targets[index].name, progress.phase);
            }
            UpdateReport::Warning(warning) => {
                warnings.lock().unwrap_or_else(PoisonError::into_inner)[index] = Some(warning);
            }
            UpdateReport::Finished(_) => {}
        };
        let (canceller, cancel) = Cancel::new();
        let updating = async {
            let results = computers.update_all(&plan.targets, &report, &cancel).await;
            let mut items = Vec::with_capacity(results.len());
            for (target, result) in plan.targets.iter().cloned().zip(results) {
                let restarted = match (&result, self.restart_followers) {
                    (UpdateResult::Published { .. }, true) => {
                        restart_followers(computers, &target).await
                    }
                    _ => Vec::new(),
                };
                items.push(Item {
                    target,
                    progress: None,
                    result: Some(result),
                    warning: None,
                    restarted,
                });
            }
            let nodes = computers
                .update_nodes(&plan.nodes, &|_, _| {}, &cancel)
                .await;
            (items, nodes)
        };
        tokio::pin!(updating);
        let mut interrupt = signal(SignalKind::interrupt()).context("watch for Ctrl-C")?;
        let (mut items, nodes) = tokio::select! {
            updated = &mut updating => updated,
            _ = interrupt.recv() => {
                eprintln!("{CANCELLING}");
                canceller.cancel();
                updating.await
            }
        };
        let mut warnings = warnings.lock().unwrap_or_else(PoisonError::into_inner);
        for (item, warning) in items.iter_mut().zip(warnings.iter_mut()) {
            item.warning = warning.take();
        }
        let nodes = plan
            .nodes
            .iter()
            .cloned()
            .zip(nodes)
            .map(|(target, result)| NodeItem {
                target,
                result: Some(result),
            })
            .collect();
        let outcome = Outcome {
            items,
            nodes,
            skipped: plan.skipped,
        };
        finish(&outcome, self.json)
    }

    /// Updates the computers of linked machine `node`.
    pub(super) async fn linked(self, node: &str, reach: &dyn ComputerReach) -> Result<ExitCode> {
        let send = async |mut request: Value| -> Result<Status> {
            request["protocol"] = PROTOCOL.into();
            let call = linked::call(node.to_owned(), AgentRequest::Updates { request });
            match reach.call(call).await {
                AgentReply::Ok(answer) => serde_json::from_value(answer).context(UNREADABLE),
                AgentReply::Error(refusal) => bail!(refusal),
            }
        };
        let started = send(json!({
            "action": "start",
            "names": self.names,
            "restart_followers": self.restart_followers,
        }))
        .await?;
        announce(&started.outcome.skipped);
        if started.outcome.items.is_empty() && started.outcome.nodes.is_empty() {
            eprintln!("{NOTHING_TO_UPDATE}");
            return Ok(ExitCode::SUCCESS);
        }
        let job = started.job;
        let phases = Phases::default();
        let mut interrupt = signal(SignalKind::interrupt()).context("watch for Ctrl-C")?;
        let mut cancelled = false;
        let mut timer = interval(POLL);
        timer.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut status = started;
        while !status.finished {
            status = tokio::select! {
                biased;
                _ = interrupt.recv(), if !cancelled => {
                    cancelled = true;
                    eprintln!("{CANCELLING}");
                    send(json!({"action": "cancel", "job": job})).await?
                }
                _ = timer.tick() => send(json!({"action": "status", "job": job})).await?,
            };
            for item in &status.outcome.items {
                if let Some(progress) = &item.progress
                    && item.result.is_none()
                {
                    phases.show(&item.target.name, progress.phase);
                }
            }
        }
        finish(&status.outcome, self.json)
    }
}

async fn restart_followers(computers: &Computers, target: &UpdateTarget) -> Vec<Restarted> {
    match computers.restart_followers(target.id).await {
        Ok(restarted) => restarted
            .into_iter()
            .map(|follower| Restarted {
                name: follower.name,
                error: match follower.outcome {
                    RestartOutcome::Restarted => None,
                    RestartOutcome::Failed { error }
                    | RestartOutcome::Skipped { reason: error } => Some(error),
                },
            })
            .collect(),
        Err(error) => vec![Restarted {
            name: target.name.clone(),
            error: Some(error.to_string()),
        }],
    }
}

fn announce(skipped: &[UpdateSkip]) {
    for skip in skipped {
        eprintln!("Skipping {}: {}.", skip.name, skip.reason);
    }
}

/// Prints how each update went, and exits with failure when one failed or was cancelled.
fn finish(outcome: &Outcome, json: bool) -> Result<ExitCode> {
    let Outcome { items, nodes, .. } = outcome;
    if json {
        println!("{}", serde_json::to_string(outcome)?);
    } else {
        for item in items {
            println!(
                "{}",
                result_text(
                    &item.target,
                    item.result.as_ref(),
                    !item.restarted.is_empty()
                )
            );
            if let Some(warning) = &item.warning {
                println!("Warning for {}: {warning}", item.target.name);
            }
            for restarted in &item.restarted {
                match &restarted.error {
                    None => println!("Restarted {}.", restarted.name),
                    Some(error) => println!("Could not restart {}: {error}", restarted.name),
                }
            }
        }
        for node in nodes {
            println!("{}", node_text(&node.target.name, node.result.as_ref()));
        }
        if nodes
            .iter()
            .any(|node| node.target.build == NodeBuild::Missing)
        {
            eprintln!("{DOWNLOAD_HINT}");
        }
    }
    let results = || items.iter().filter_map(|item| item.result.as_ref());
    let node_results = || nodes.iter().filter_map(|node| node.result.as_ref());
    if results().any(|result| matches!(result, UpdateResult::Cancelled))
        || node_results().any(|result| matches!(result, NodeUpdateResult::Cancelled))
    {
        return Ok(ExitCode::from(INTERRUPTED_EXIT));
    }
    let failed = results().any(|result| matches!(result, UpdateResult::Failed { .. }))
        || node_results().any(|result| matches!(result, NodeUpdateResult::Failed { .. }))
        || items
            .iter()
            .flat_map(|item| &item.restarted)
            .any(|restarted| restarted.error.is_some());
    Ok(match failed {
        true => ExitCode::FAILURE,
        false => ExitCode::SUCCESS,
    })
}

fn phase_text(phase: UpdatePhase) -> &'static str {
    match phase {
        UpdatePhase::Waiting => "waiting for a free slot",
        UpdatePhase::Starting => "starting",
        UpdatePhase::Upgrading => "upgrading packages",
        UpdatePhase::Stopping => "stopping",
        UpdatePhase::Sealing => "sealing a new version",
        UpdatePhase::Previewing => "testing the new version",
        UpdatePhase::Publishing => "publishing",
    }
}

fn result_text(target: &UpdateTarget, result: Option<&UpdateResult>, restarted: bool) -> String {
    let name = &target.name;
    match result {
        Some(UpdateResult::Updated) => format!("Updated {name}."),
        Some(UpdateResult::UpToDate) => format!("{name} is up to date."),
        Some(UpdateResult::Published { version }) if target.linked.is_empty() || restarted => {
            format!("Published version {version} of template {name}.")
        }
        Some(UpdateResult::Published { version }) => format!(
            "Published version {version} of template {name}. Its linked computers that follow the current version get it when they next start."
        ),
        Some(UpdateResult::Unpublished) => format!(
            "Upgraded template {name}'s draft. It was running, so no version was published. Seal and publish it when it is ready."
        ),
        Some(UpdateResult::Skipped { reason }) => format!("Skipped {name}: {reason}."),
        Some(UpdateResult::Failed { error }) => format!("Could not update {name}: {error}"),
        Some(UpdateResult::Cancelled) | None => format!("Cancelled updating {name}."),
    }
}

fn node_text(name: &str, result: Option<&NodeUpdateResult>) -> String {
    match result {
        Some(NodeUpdateResult::UpToDate) => format!("Caudra in {name} is up to date."),
        Some(NodeUpdateResult::Restarted) => {
            format!("Updated Caudra in {name}. The computer kept running.")
        }
        Some(NodeUpdateResult::Staged) => {
            format!("Caudra in {name} is updated when the computer next starts.")
        }
        Some(NodeUpdateResult::Skipped { reason }) => {
            format!("Skipped Caudra in {name}: {reason}.")
        }
        Some(NodeUpdateResult::Failed { error }) => {
            format!("Could not update Caudra in {name}: {error}")
        }
        Some(NodeUpdateResult::Cancelled) | None => {
            format!("Cancelled updating Caudra in {name}.")
        }
    }
}

#[cfg(test)]
mod tests {
    use caudra_storage::id::ComputerId;
    use test_case::test_case;

    use super::*;

    const NAME: &str = "web";
    const VERSION: u32 = 3;

    fn target(linked: &[&str]) -> UpdateTarget {
        UpdateTarget {
            id: ComputerId::generate(),
            name: NAME.to_owned(),
            template: !linked.is_empty(),
            running: false,
            linked: linked.iter().map(|name| (*name).to_owned()).collect(),
            keeps_firewall: false,
            hides_others: false,
        }
    }

    #[test_case(&[], false, UpdateResult::Published { version: VERSION }, "Published version 3 of template web."; "published_without_linked")]
    #[test_case(&["dev"], false, UpdateResult::Published { version: VERSION }, "Published version 3 of template web. Its linked computers that follow the current version get it when they next start."; "published_to_linked")]
    #[test_case(&["dev"], true, UpdateResult::Published { version: VERSION }, "Published version 3 of template web."; "published_and_restarted")]
    #[test_case(&[], false, UpdateResult::UpToDate, "web is up to date."; "up_to_date")]
    fn results_read_as_sentences(
        linked: &[&str],
        restarted: bool,
        result: UpdateResult,
        expected: &str,
    ) {
        assert_eq!(
            result_text(&target(linked), Some(&result), restarted),
            expected
        );
    }

    #[test_case(UpdateResult::Updated, vec![], ExitCode::SUCCESS; "updated")]
    #[test_case(UpdateResult::Failed { error: NAME.to_owned() }, vec![], ExitCode::FAILURE; "failed")]
    #[test_case(UpdateResult::Cancelled, vec![], ExitCode::from(INTERRUPTED_EXIT); "cancelled")]
    #[test_case(UpdateResult::Published { version: VERSION }, vec![Restarted { name: NAME.to_owned(), error: Some(NAME.to_owned()) }], ExitCode::FAILURE; "failed_restart")]
    fn the_exit_code_tells_whether_every_update_went_through(
        result: UpdateResult,
        restarted: Vec<Restarted>,
        expected: ExitCode,
    ) {
        let outcome = Outcome {
            items: vec![Item {
                target: target(&[]),
                progress: None,
                result: Some(result),
                warning: None,
                restarted,
            }],
            nodes: Vec::new(),
            skipped: Vec::new(),
        };
        assert_eq!(finish(&outcome, true).unwrap(), expected);
    }

    #[test_case(NodeUpdateResult::Restarted, "Updated Caudra in web. The computer kept running.", ExitCode::SUCCESS; "restarted")]
    #[test_case(NodeUpdateResult::Staged, "Caudra in web is updated when the computer next starts.", ExitCode::SUCCESS; "staged")]
    #[test_case(NodeUpdateResult::Skipped { reason: NAME.to_owned() }, "Skipped Caudra in web: web.", ExitCode::SUCCESS; "skipped")]
    #[test_case(NodeUpdateResult::Failed { error: NAME.to_owned() }, "Could not update Caudra in web: web", ExitCode::FAILURE; "failed")]
    #[test_case(NodeUpdateResult::Cancelled, "Cancelled updating Caudra in web.", ExitCode::from(INTERRUPTED_EXIT); "cancelled")]
    fn a_node_update_tells_its_result(result: NodeUpdateResult, text: &str, expected: ExitCode) {
        assert_eq!(node_text(NAME, Some(&result)), text);
        let outcome = Outcome {
            items: Vec::new(),
            nodes: vec![NodeItem {
                target: NodeUpdate {
                    id: ComputerId::generate(),
                    name: NAME.to_owned(),
                    running: true,
                    build: NodeBuild::Ready,
                },
                result: Some(result),
            }],
            skipped: Vec::new(),
        };
        assert_eq!(finish(&outcome, true).unwrap(), expected);
    }

    #[test]
    fn a_linked_machine_that_predates_node_updates_and_warnings_is_understood() {
        let item = json!({"target": target(&[]), "result": UpdateResult::Updated});
        let status = json!({"job": 1, "finished": true, "items": [item], "skipped": []});
        let status: Status = serde_json::from_value(status).unwrap();
        assert!(status.outcome.nodes.is_empty());
        assert_eq!(status.outcome.items[0].warning, None);
    }
}
