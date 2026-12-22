//! `caudra serve firewall`: the firewall profiles the running hub gives the machines it manages.

#[cfg(not(caudra_computers))]
use std::process::ExitCode;

#[cfg(not(caudra_computers))]
use color_eyre::{Result, eyre::bail};

#[cfg(not(caudra_computers))]
use crate::cli::HubFirewallAction;

#[cfg(not(caudra_computers))]
const UNSUPPORTED_HOST: &str = "hub firewall profiles need a build that runs computers: Linux with KVM, or a native Apple Silicon build on macOS 14 or later";

#[cfg(not(caudra_computers))]
pub(super) fn run(_action: HubFirewallAction) -> Result<ExitCode> {
    bail!(UNSUPPORTED_HOST)
}

#[cfg(caudra_computers)]
pub(super) use computers::run;

#[cfg(caudra_computers)]
mod computers {
    use std::fs;
    use std::io::{self, IsTerminal, Write};
    use std::process::ExitCode;

    use caudra_serve::{
        HubProfileEdit, HubRules, Running, assign_hub_firewall, create_hub_firewall,
        edit_hub_firewall, hub_firewall_lines, hub_firewall_profile_lines, import_hub_firewall,
        remove_hub_firewall, review_hub_firewall,
    };
    use color_eyre::Result;
    use color_eyre::eyre::{Context, OptionExt, bail, ensure};

    use super::super::computer::firewall::{parse_policy, presets_of};
    use super::super::serve::running_hub;
    use crate::cli::{HubFirewallAction, HubFirewallRules};

    const RULES_REQUIRED: &str = "Give the profile's rules with --policy or --policy-file.";
    const NOTHING_TO_EDIT: &str = "Give a new --name, or new rules with --policy or --policy-file.";
    const UNREADABLE_POLICY_FILE: &str = "The file does not hold a firewall policy in JSON.";
    const NOTHING_HELD_BACK: &str = "No machine holds back this profile's rules.";
    const CONFIRM_OUTSIDE_TERMINAL: &str =
        "Nothing was saved. Review the computers above, then run again with --confirm.";
    const SAVE_QUESTION: &str = "Save? [y/N] ";
    const NOT_SAVED: &str = "Nothing was saved.";
    const YES_ANSWERS: [&str; 2] = ["y", "yes"];

    pub(in crate::cmd) fn run(action: HubFirewallAction) -> Result<ExitCode> {
        let Some(running) = running_hub()? else {
            return Ok(ExitCode::FAILURE);
        };
        let reach = |all_nodes| HubProfileEdit {
            all_nodes: Some(all_nodes),
            ..HubProfileEdit::default()
        };
        let printed = match action {
            HubFirewallAction::List => hub_firewall_lines(&running)?,
            HubFirewallAction::Show { id } => hub_firewall_profile_lines(&running, &id)?,
            HubFirewallAction::Create { name, rules, all } => {
                let rules = rules_of(&rules)?.ok_or_eyre(RULES_REQUIRED)?;
                create_hub_firewall(&running, &name, &rules, all)?
            }
            HubFirewallAction::Edit {
                id,
                name,
                rules,
                confirm,
            } => {
                let rules = rules_of(&rules)?;
                if name.is_none() && rules.is_none() {
                    bail!(NOTHING_TO_EDIT);
                }
                let edit = HubProfileEdit {
                    name,
                    rules,
                    ..HubProfileEdit::default()
                };
                match confirmed_save(&running, &id, edit, confirm)? {
                    Some(saved) => saved,
                    None => return Ok(ExitCode::FAILURE),
                }
            }
            HubFirewallAction::Review { id, confirm } => {
                match confirmed_save(&running, &id, HubProfileEdit::default(), confirm)? {
                    Some(saved) => saved,
                    None => return Ok(ExitCode::FAILURE),
                }
            }
            HubFirewallAction::Assign { id, all: true, .. } => {
                let edit = reach(true);
                let review = review_hub_firewall(&running, &id, &edit)?;
                edit_hub_firewall(&running, &id, edit, review)?
            }
            HubFirewallAction::Withdraw { id, all: true, .. } => {
                let edit = reach(false);
                let review = review_hub_firewall(&running, &id, &edit)?;
                edit_hub_firewall(&running, &id, edit, review)?
            }
            HubFirewallAction::Assign { id, nodes, .. } => {
                assign_hub_firewall(&running, &id, &nodes, true)?
            }
            HubFirewallAction::Withdraw { id, nodes, .. } => {
                assign_hub_firewall(&running, &id, &nodes, false)?
            }
            HubFirewallAction::Remove { id } => remove_hub_firewall(&running, &id)?,
            HubFirewallAction::Import { profile } => {
                import_hub_firewall(&running, &profile.node, &profile.name)?
            }
        };
        println!("{printed}");
        Ok(ExitCode::SUCCESS)
    }

    /// Saves `edit` of hub profile `id` once the computers its review lists, if any, are
    /// confirmed, by `confirm` or an answer in a terminal, and answers what to print. A review of
    /// an empty `edit` that finds nothing held back says so. `None` when nothing was saved.
    fn confirmed_save(
        running: &Running,
        id: &str,
        edit: HubProfileEdit,
        confirm: bool,
    ) -> Result<Option<String>> {
        let review = review_hub_firewall(running, id, &edit)?;
        match &review.preview {
            None if edit.reviews_only() => {
                return Ok(Some(NOTHING_HELD_BACK.to_owned()));
            }
            None => {}
            Some(preview) => {
                println!("{preview}");
                if !confirm {
                    ensure!(io::stdin().is_terminal(), CONFIRM_OUTSIDE_TERMINAL);
                    print!("{SAVE_QUESTION}");
                    io::stdout().flush()?;
                    let mut answer = String::new();
                    io::stdin().read_line(&mut answer)?;
                    if !YES_ANSWERS.contains(&answer.trim().to_ascii_lowercase().as_str()) {
                        println!("{NOT_SAVED}");
                        return Ok(None);
                    }
                }
            }
        }
        Ok(Some(edit_hub_firewall(running, id, edit, review)?))
    }

    /// The rules `input` gives: presets by name, so the hub keeps them, else a policy.
    fn rules_of(input: &HubFirewallRules) -> Result<Option<HubRules>> {
        if let Some(path) = &input.policy_file {
            let text =
                fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
            let policy = serde_json::from_str(&text).context(UNREADABLE_POLICY_FILE)?;
            return Ok(Some(HubRules::Policy(policy)));
        }
        input
            .policy
            .as_deref()
            .map(|policy| match presets_of(policy) {
                Some(presets) => Ok(HubRules::Presets(presets.to_owned())),
                None => parse_policy(policy).map(HubRules::Policy),
            })
            .transpose()
    }
}
