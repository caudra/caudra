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
    use std::fs::File;
    use std::io::{self, IsTerminal, Read, Write};
    use std::process::ExitCode;

    use caudra_serve::{
        HubFirewallSaid, HubProfileEdit, HubRules, Running, assign_hub_firewall,
        create_hub_firewall, edit_hub_firewall, hub_firewall_lines, hub_firewall_profile_lines,
        import_hub_firewall, remove_hub_firewall, review_hub_firewall,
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
    /// Far more than a policy of the most rules takes, so a wrong path fails before it fills
    /// memory.
    const MAX_POLICY_FILE_BYTES: u64 = 1024 * 1024;

    pub(in crate::cmd) fn run(action: HubFirewallAction) -> Result<ExitCode> {
        let Some(running) = running_hub()? else {
            return Ok(ExitCode::FAILURE);
        };
        let reach = |all_nodes| HubProfileEdit {
            all_nodes: Some(all_nodes),
            ..HubProfileEdit::default()
        };
        let said: HubFirewallSaid = match action {
            HubFirewallAction::List { json } => hub_firewall_lines(&running, json)?.into(),
            HubFirewallAction::Show { id, json } => {
                hub_firewall_profile_lines(&running, &id, json)?.into()
            }
            HubFirewallAction::Create { name, rules, all } => {
                let rules = rules_of(&rules)?.ok_or_eyre(RULES_REQUIRED)?;
                create_hub_firewall(&running, &name, &rules, all)?.into()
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
                    Some(saved) => saved.into(),
                    None => return Ok(ExitCode::FAILURE),
                }
            }
            HubFirewallAction::Review { id, confirm } => {
                match confirmed_save(&running, &id, HubProfileEdit::default(), confirm)? {
                    Some(saved) => saved.into(),
                    None => return Ok(ExitCode::FAILURE),
                }
            }
            HubFirewallAction::Assign { id, all: true, .. } => {
                let edit = reach(true);
                let review = review_hub_firewall(&running, &id, &edit)?;
                edit_hub_firewall(&running, edit, review)?.into()
            }
            HubFirewallAction::Withdraw { id, all: true, .. } => {
                let edit = reach(false);
                let review = review_hub_firewall(&running, &id, &edit)?;
                edit_hub_firewall(&running, edit, review)?.into()
            }
            HubFirewallAction::Assign { id, nodes, .. } => {
                assign_hub_firewall(&running, &id, &nodes, true)?
            }
            HubFirewallAction::Withdraw { id, nodes, .. } => {
                assign_hub_firewall(&running, &id, &nodes, false)?
            }
            HubFirewallAction::Remove { id } => remove_hub_firewall(&running, &id)?.into(),
            HubFirewallAction::Import { profile, name } => {
                import_hub_firewall(&running, &profile.node, &profile.name, name.as_deref())?
            }
        };
        println!("{}", said.lines);
        Ok(if said.refused {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        })
    }

    /// Saves `edit` of hub profile `id`, a name or id, once the computers its review lists, if
    /// any, are confirmed, by `confirm` or an answer in a terminal, and answers what to print. A
    /// review of an empty `edit` that finds nothing held back says so. `None` when nothing was
    /// saved.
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
        Ok(Some(edit_hub_firewall(running, edit, review)?))
    }

    /// The rules `input` gives: presets by name, so the hub keeps them, else a policy.
    fn rules_of(input: &HubFirewallRules) -> Result<Option<HubRules>> {
        if let Some(path) = &input.policy_file {
            let mut text = String::new();
            File::open(path)
                .and_then(|file| {
                    file.take(MAX_POLICY_FILE_BYTES + 1)
                        .read_to_string(&mut text)
                })
                .with_context(|| format!("read {}", path.display()))?;
            ensure!(
                u64::try_from(text.len()).is_ok_and(|bytes| bytes <= MAX_POLICY_FILE_BYTES),
                "The policy file is over {} KiB, more than any firewall policy holds.",
                MAX_POLICY_FILE_BYTES / 1024
            );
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

    #[cfg(test)]
    mod tests {
        use std::fs;

        use caudra_computer::firewall::Policy;
        use caudra_serve::HubRules;
        use tempfile::TempDir;
        use test_case::test_case;

        use super::{MAX_POLICY_FILE_BYTES, rules_of};
        use crate::cli::HubFirewallRules;

        const POLICY_FILE: &str = "policy.json";

        #[test_case(0 => true ; "a_policy")]
        #[test_case(MAX_POLICY_FILE_BYTES => false ; "a_policy_padded_past_the_cap")]
        fn a_policy_file_reads_only_up_to_the_cap(padding: u64) -> bool {
            let temp = TempDir::new().unwrap();
            let path = temp.path().join(POLICY_FILE);
            let policy = serde_json::to_string(&Policy::offline()).unwrap();
            let padded = " ".repeat(usize::try_from(padding).unwrap()) + &policy;
            fs::write(&path, padded).unwrap();
            let input = HubFirewallRules {
                policy: None,
                policy_file: Some(path),
            };

            match rules_of(&input) {
                Ok(Some(HubRules::Policy(read))) => read == Policy::offline(),
                Ok(_) => panic!("the file named no policy"),
                Err(_) => false,
            }
        }
    }
}
