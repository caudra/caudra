//! `caudra commissions`: the commissions of the hub this machine's server
//! runs, which the owner reads and decides as `caudra agents` reaches the
//! hub's agents.

use std::io::{self, Write};
use std::sync::Arc;

use caudra_agent::peers::commission::INTERRUPT_DOWNGRADED;
use caudra_agent::peers::handle_address;
use caudra_serve::commissions::{
    CommissionFilter, CommissionView, CommissionsError, Decision, Guidance, OwnerAction,
    decide_commission, guide_commission, keeps_commissions, list_commissions, show_commission,
};
use caudra_storage::StateDir;
use caudra_storage::id::CommissionId;
use caudra_storage::messages::{Approval, CommissionNote, NoteKind};
use caudra_ui::{CommissionDesk, DeskError, OwnerCommission};
use clap::ValueEnum;
use color_eyre::Result;
use color_eyre::eyre::{Context, bail};
use futures_lite::future::Boxed;

use super::message::{SEPARATOR, local_time};
use crate::cli::{Cli, CommissionAction, CommissionTarget};

const LOCAL_ONLY: &str =
    "commissions live on this machine's hub; drop --ephemeral and any remote Workcell selector";
const NO_COMMISSIONS: &str = "No commissions";
const ARROW: &str = "→";
const UNNAMED: &str = "an agent without a name";
const AWAITING_APPROVAL: &str = "awaiting your approval";
const REVISION_LABEL: &str = "revision";
const DEADLINE_LABEL: &str = "due";
const REQUESTED_LABEL: &str = "requested";
const PROGRESS_LABEL: &str = "progress";
const RESULT_LABEL: &str = "result";
const REASON_LABEL: &str = "reason";
const REPORT_LABEL: &str = "report";
const GUIDANCE_LABEL: &str = "guidance";
const FROM_OWNER: &str = "from the owner";
const FROM_REQUESTER: &str = "from the requester";
const INTERRUPTING: &str = ", interrupt";
const ATTEMPT_LABEL: &str = "attempt";
const IN_SESSION: &str = "in session";
const ENDED_LABEL: &str = "ended";

pub fn run(action: CommissionAction, cli: &Cli) -> Result<()> {
    if cli.workcell.is_set() || cli.ephemeral {
        bail!(LOCAL_ONLY);
    }
    let state = StateDir::resolve().context("resolve data directory")?;
    on_hub(&state, action, &mut io::stdout().lock())
}

fn on_hub(state: &StateDir, action: CommissionAction, out: &mut impl Write) -> Result<()> {
    let (target, action, reason) = match action {
        CommissionAction::List {
            state: wanted,
            awaiting_approval,
            agent,
            limit,
            json,
        } => {
            let filter = CommissionFilter {
                state: wanted.map(name),
                approval: awaiting_approval.then(|| Approval::Pending.as_str().to_owned()),
                agent,
                requester: None,
                before: None,
                limit: usize::try_from(limit).ok(),
            };
            let listed = list_commissions(state, &filter)?;
            if listed.items.is_empty() && !json {
                writeln!(out, "{NO_COMMISSIONS}")?;
            }
            return listed
                .items
                .iter()
                .try_for_each(|commission| write_commission(out, commission, json));
        }
        CommissionAction::Show(target) => {
            let shown = show_commission(state, &target.commission)?;
            return write_commission(out, &shown, target.json);
        }
        CommissionAction::Guide {
            target,
            text,
            interrupt,
        } => {
            let guidance = Guidance {
                text,
                interrupt,
                revision: revision(state, &target)?,
            };
            let guided = guide_commission(state, &target.commission, &guidance)?;
            write_commission(out, &guided.commission, target.json)?;
            if guided.downgraded && !target.json {
                writeln!(out, "{INTERRUPT_DOWNGRADED}")?;
            }
            return Ok(());
        }
        CommissionAction::Approve(target) => (target, OwnerAction::Approve, None),
        CommissionAction::Reject { target, reason } => (target, OwnerAction::Reject, Some(reason)),
        CommissionAction::Cancel { target, reason } => (target, OwnerAction::Cancel, Some(reason)),
    };
    let decided = decide(state, &target, action, reason)?;
    write_commission(out, &decided, target.json)
}

/// The revision `target` names, or else the current one.
fn revision(state: &StateDir, target: &CommissionTarget) -> Result<u32> {
    Ok(match target.revision {
        Some(revision) => revision,
        None => {
            show_commission(state, &target.commission)?
                .commission
                .revision
        }
    })
}

/// The owner's `action` on `target`, at the revision it names or else the
/// current one.
fn decide(
    state: &StateDir,
    target: &CommissionTarget,
    action: OwnerAction,
    reason: Option<String>,
) -> Result<CommissionView> {
    let decision = Decision {
        revision: revision(state, target)?,
        reason,
    };
    Ok(decide_commission(
        state,
        &target.commission,
        action,
        &decision,
    )?)
}

/// The name the hub stores for `value`, as clap spells it.
fn name(value: impl ValueEnum) -> String {
    value
        .to_possible_value()
        .map(|possible| possible.get_name().replace('-', "_"))
        .unwrap_or_default()
}

/// The TUI's way to the commissions of the hub the server of `state` runs, as their owner.
pub(crate) struct OwnerDesk {
    state: StateDir,
}

impl OwnerDesk {
    pub(crate) fn shared(state: StateDir) -> Arc<dyn CommissionDesk> {
        Arc::new(Self { state })
    }

    fn on<T: Send + 'static>(
        &self,
        work: impl FnOnce(&StateDir) -> Result<T, CommissionsError> + Send + 'static,
    ) -> Boxed<Result<T, DeskError>> {
        let state = self.state.clone();
        Box::pin(async move {
            smol::unblock(move || work(&state))
                .await
                .map_err(|error| match error {
                    CommissionsError::NotTheHub => DeskError::NotTheHub,
                    error => DeskError::Refused(error.to_string()),
                })
        })
    }
}

impl CommissionDesk for OwnerDesk {
    fn on_hub(&self) -> bool {
        keeps_commissions(&self.state)
    }

    fn show(&self, id: CommissionId) -> Boxed<Result<OwnerCommission, DeskError>> {
        self.on(move |state| {
            let view = show_commission(state, &id)?;
            Ok(OwnerCommission {
                commission: view.commission,
                assignee_alias: view.assignee_alias,
                machine: view.watch.and_then(|place| place.machine),
            })
        })
    }

    fn guide(
        &self,
        id: CommissionId,
        text: String,
        interrupt: bool,
    ) -> Boxed<Result<(), DeskError>> {
        self.on(move |state| {
            let revision = show_commission(state, &id)?.commission.revision;
            let guidance = Guidance {
                text,
                interrupt,
                revision,
            };
            guide_commission(state, &id, &guidance).map(drop)
        })
    }

    fn cancel(&self, id: CommissionId, reason: String) -> Boxed<Result<(), DeskError>> {
        self.on(move |state| {
            let decision = Decision {
                revision: show_commission(state, &id)?.commission.revision,
                reason: Some(reason),
            };
            decide_commission(state, &id, OwnerAction::Cancel, &decision).map(drop)
        })
    }
}

fn write_commission(out: &mut impl Write, view: &CommissionView, json: bool) -> Result<()> {
    if json {
        writeln!(out, "{}", serde_json::to_string(view)?)?;
    } else {
        writeln!(out, "{}", render(view))?;
        if let Some(text) = &view.text {
            writeln!(out, "  {text}")?;
        }
        for note in &view.notes {
            writeln!(out, "  {}: {}", note_heading(note), note.body)?;
        }
    }
    Ok(())
}

fn note_heading(note: &CommissionNote) -> String {
    match note.kind {
        NoteKind::Guidance => format!(
            "{GUIDANCE_LABEL} {} ({}{})",
            note.seq,
            if note.author.is_some() {
                FROM_REQUESTER
            } else {
                FROM_OWNER
            },
            if note.interrupt { INTERRUPTING } else { "" }
        ),
        kind => format!("{REPORT_LABEL} {} ({})", note.seq, kind.as_str()),
    }
}

fn render(view: &CommissionView) -> String {
    let commission = &view.commission;
    let party =
        |alias: &Option<String>| alias.as_deref().map_or(UNNAMED.to_owned(), handle_address);
    let mut parts = vec![
        commission.id.to_string(),
        format!(
            "{} {ARROW} {}",
            party(&view.requester_alias),
            party(&view.assignee_alias)
        ),
        commission.state.to_string(),
    ];
    if commission.approval == Approval::Pending {
        parts.push(AWAITING_APPROVAL.to_owned());
    }
    parts.push(format!("{REVISION_LABEL} {}", commission.revision));
    if let Some(deadline) = commission.deadline_ms {
        parts.push(format!("{DEADLINE_LABEL} {}", local_time(deadline)));
    }
    parts.push(format!(
        "{REQUESTED_LABEL} {}",
        local_time(commission.created_ms)
    ));
    if let Some(live) = &commission.live {
        parts.push(format!(
            "{ATTEMPT_LABEL} {} {IN_SESSION} {}",
            live.attempt, live.session
        ));
        if let Some(finished) = live.finished_ms {
            parts.push(format!("{ENDED_LABEL} {}", local_time(finished)));
        }
    }
    for (label, value) in [
        (PROGRESS_LABEL, &commission.progress),
        (RESULT_LABEL, &commission.result),
        (REASON_LABEL, &commission.reason),
    ] {
        if let Some(value) = value {
            parts.push(format!("{label} {value}"));
        }
    }
    parts.join(SEPARATOR)
}

#[cfg(test)]
mod tests {
    use caudra_storage::messages::CommissionState;
    use clap::Parser;
    use test_case::test_case;

    use super::name;
    use crate::cli::{Cli, Command, CommissionAction, CommissionStateArg};

    const ID: &str = "com_01m74j70wseejvse8rx38arjz7";

    fn parsed(args: &[&str]) -> Option<CommissionAction> {
        match Cli::try_parse_from(args).ok()?.command? {
            Command::Commissions { action } => Some(action),
            _ => None,
        }
    }

    #[test_case(&["caudra", "commissions", "list", "--state", "in-progress", "--agent", "@builder"], true; "list_filtered")]
    #[test_case(&["caudra", "commissions", "list", "--awaiting-approval", "--json"], true; "list_awaiting")]
    #[test_case(&["caudra", "commissions", "list", "--state", "sleeping"], false; "unknown_state")]
    #[test_case(&["caudra", "commissions", "show", ID], true; "show")]
    #[test_case(&["caudra", "commissions", "show", "agt_01m74j70wseejvse8rx38arjz7"], false; "show_another_kind_of_id")]
    #[test_case(&["caudra", "commissions", "approve", ID, "--revision", "2"], true; "approve")]
    #[test_case(&["caudra", "commissions", "reject", ID, "--reason", "Not now"], true; "reject")]
    #[test_case(&["caudra", "commissions", "reject", ID], false; "reject_needs_a_reason")]
    #[test_case(&["caudra", "commissions", "cancel", ID, "--reason", "Superseded"], true; "cancel")]
    #[test_case(&["caudra", "commissions", "cancel", ID], false; "cancel_needs_a_reason")]
    #[test_case(&["caudra", "commissions", "guide", ID, "Use the release branch"], true; "guide")]
    #[test_case(&["caudra", "commissions", "guide", ID, "Stop and rebase", "--interrupt", "--revision", "3"], true; "guide_with_an_interrupt")]
    #[test_case(&["caudra", "commissions", "guide", ID], false; "guide_needs_text")]
    fn commission_commands_parse_only_when_complete(args: &[&str], accepted: bool) {
        assert_eq!(parsed(args).is_some(), accepted);
    }

    #[test_case(CommissionStateArg::InProgress, CommissionState::InProgress; "two_words")]
    #[test_case(CommissionStateArg::Requested, CommissionState::Requested; "one_word")]
    fn a_state_filter_names_the_state_as_the_hub_stores_it(
        state: CommissionStateArg,
        stored: CommissionState,
    ) {
        assert_eq!(name(state), stored.as_str());
    }
}
