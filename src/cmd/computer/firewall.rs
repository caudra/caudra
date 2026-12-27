use std::collections::{BTreeMap, BTreeSet};
use std::process::ExitCode;
use std::slice;

use caudra_agent::tools::native::computer::wire::AgentRequest;
use caudra_computer::firewall::{Decision, Policy, Protocol, Reason, Review, WarningKind};
use caudra_computer::registry::{FIREWALL_PROTOCOL, FirewallAction, FirewallTarget};
use caudra_storage::computers::{FirewallProfileId, ProfileSource};
use caudra_storage::id::ComputerId;
use color_eyre::Result;
use color_eyre::eyre::{Context, OptionExt, bail};
use serde::Deserialize;
use serde_json::Value;

use crate::cli::{FirewallCommand, FirewallComputer, FirewallPolicy, FirewallProtocol};

const PROTOCOL: &str = "protocol";
const LIVE: &str = "live";
const NEXT_START: &str = "next_start";
const UNKNOWN: &str = "unknown";
const LOCAL_SOURCE: &str = "local";
const HUB_SOURCE: &str = "hub";
const DETACHED_SOURCE: &str = "detached";
const INVALID_POLICY: &str =
    "Use offline, internet, a versioned preset or a firewall policy in JSON.";
const LIMITS: &str = "@public means any public address. Rules limit destinations and ports, not HTTP methods or uploads.";
const DUPLICATE_TARGET: &str = "List each computer only once with --target.";
const UNREADABLE: &str =
    "Cannot read the firewall result. Check `computer firewall list` before trying again.";
const INCOMPLETE: &str = "The firewall results do not match the reviewed computers. Check `computer firewall list` before trying again.";

impl From<&FirewallComputer> for FirewallTarget {
    fn from(target: &FirewallComputer) -> Self {
        Self {
            id: target.id,
            boot: target.boot,
            revision: target.revision,
        }
    }
}

fn policy(input: &FirewallPolicy) -> Result<Policy> {
    parse_policy(&input.policy)
}

pub(crate) fn parse_policy(input: &str) -> Result<Policy> {
    match input.trim() {
        "offline" => Ok(Policy::offline()),
        "internet" => Ok(Policy::internet()),
        keys if presets_of(keys).is_some() => Ok(Policy::from_presets(keys)?),
        json => serde_json::from_str(json).context(INVALID_POLICY),
    }
}

/// The versioned presets `input` names, such as `github@1+development@1`, when it names any.
pub(crate) fn presets_of(input: &str) -> Option<&str> {
    let keys = input.trim();
    (!keys.starts_with('{') && keys.contains('@')).then_some(keys)
}

pub(super) fn request(command: &FirewallCommand) -> Result<FirewallAction> {
    Ok(match command {
        FirewallCommand::List => FirewallAction::List,
        FirewallCommand::Review(input) => FirewallAction::Review {
            policy: policy(input)?,
        },
        FirewallCommand::Check {
            input,
            destination,
            protocol,
            port,
        } => FirewallAction::Check {
            policy: policy(input)?,
            destination: destination.clone(),
            protocol_name: match protocol {
                FirewallProtocol::Tcp => Protocol::Tcp,
                FirewallProtocol::Udp => Protocol::Udp,
            },
            port: *port,
        },
        FirewallCommand::Apply { target, input, .. } => FirewallAction::Apply {
            target: target.into(),
            policy: policy(input)?,
        },
        FirewallCommand::Block(target) => FirewallAction::Block {
            target: target.into(),
        },
        FirewallCommand::Attach {
            target, profile, ..
        } => FirewallAction::Attach {
            target: target.into(),
            profile: profile.profile,
            revision: profile.profile_revision,
        },
        FirewallCommand::CreateProfile { name, input } => FirewallAction::CreateProfile {
            name: name.clone(),
            policy: policy(input)?,
        },
        FirewallCommand::UpdateProfile {
            profile,
            targets,
            input,
            ..
        } => {
            let mut ids = BTreeSet::new();
            if targets.iter().any(|target| !ids.insert(target.id)) {
                bail!(DUPLICATE_TARGET);
            }
            FirewallAction::UpdateProfile {
                profile: profile.profile,
                revision: profile.profile_revision,
                targets: targets.iter().map(FirewallTarget::from).collect(),
                policy: policy(input)?,
            }
        }
        FirewallCommand::KeepProfile { profile } => FirewallAction::KeepProfile {
            profile: profile.profile,
            revision: profile.profile_revision,
        },
        FirewallCommand::DeleteProfile { profile, .. } => FirewallAction::RemoveProfile {
            profile: profile.profile,
            revision: profile.profile_revision,
        },
    })
}

pub(super) fn linked(command: &FirewallCommand) -> Result<AgentRequest> {
    let mut request = serde_json::to_value(request(command)?)?;
    request[PROTOCOL] = FIREWALL_PROTOCOL.into();
    Ok(AgentRequest::Firewall { request })
}

#[derive(Deserialize)]
struct Computer {
    id: ComputerId,
    name: String,
    boot: Option<u64>,
    revision: Option<u64>,
    profile: Option<FirewallProfileId>,
    policy: Option<Policy>,
    status: String,
    error: Option<String>,
}

impl Computer {
    fn confirmed(&self) -> bool {
        self.error.is_none() && matches!(self.status.as_str(), LIVE | NEXT_START)
    }

    fn matches_target(&self, target: &FirewallComputer) -> bool {
        !self.confirmed()
            || (self.boot == Some(target.boot)
                && self
                    .revision
                    .is_some_and(|revision| revision.checked_sub(1) == Some(target.revision)))
    }
}

#[derive(Deserialize)]
struct Profile {
    id: FirewallProfileId,
    name: String,
    revision: u64,
    policy: Policy,
    #[serde(default)]
    source: Option<ProfileSource>,
}

impl Profile {
    /// Where the profile comes from, naming the hub profile a hub's copy follows or a detached one
    /// kept.
    fn source_text(&self) -> String {
        match &self.source {
            None | Some(ProfileSource::Local) => LOCAL_SOURCE.to_owned(),
            Some(ProfileSource::Hub { profile, .. }) => format!("{HUB_SOURCE} {profile}"),
            Some(ProfileSource::Detached { profile, .. }) => format!("{DETACHED_SOURCE} {profile}"),
        }
    }

    fn print_row(&self) -> Result<()> {
        println!(
            "{}  {}  {}  {}  {}",
            self.id,
            self.name,
            self.revision,
            self.source_text(),
            serde_json::to_string(&self.policy)?
        );
        Ok(())
    }

    fn print(&self) -> Result<()> {
        println!(
            "Profile {}  {}  revision {}  {}",
            self.id,
            self.name,
            self.revision,
            serde_json::to_string(&self.policy)?
        );
        Ok(())
    }
}

fn print_computers(
    answer: &Value,
    json: bool,
    reviewed: Option<&[FirewallComputer]>,
) -> Result<ExitCode> {
    let computers = Vec::<Computer>::deserialize(&answer["computers"]).context(UNREADABLE)?;
    if reviewed.is_none() {
        if answer[PROTOCOL] != FIREWALL_PROTOCOL {
            bail!(UNREADABLE);
        }
        let profiles = Vec::<Profile>::deserialize(&answer["profiles"]).context(UNREADABLE)?;
        if !json {
            if let Some(presets) = answer["presets"].as_array() {
                println!("{LIMITS}");
                for preset in presets {
                    let id = preset["id"].as_str().ok_or_eyre(UNREADABLE)?;
                    let name = preset["name"].as_str().ok_or_eyre(UNREADABLE)?;
                    println!(
                        "Preset {id}@{}  {name}  {}",
                        preset["version"], preset["policy"]
                    );
                }
            }
            if computers.is_empty() && profiles.is_empty() {
                println!("No computers or firewall profiles yet.");
            }
            if !profiles.is_empty() {
                println!("PROFILE  NAME  REVISION  SOURCE  POLICY");
            }
            for profile in profiles {
                profile.print_row()?;
            }
            if !computers.is_empty() {
                println!("NAME  STATUS  ID:BOOT:REVISION  PROFILE  POLICY");
            }
        }
    }
    let mut failed = false;
    for computer in &computers {
        failed |= if reviewed.is_some() {
            !computer.confirmed()
        } else {
            computer.error.is_some() || computer.status == UNKNOWN
        };
        if json {
            continue;
        }
        print!("{}  {}  {}", computer.name, computer.status, computer.id);
        if let (Some(boot), Some(revision)) = (computer.boot, computer.revision) {
            print!(":{boot}:{revision}");
        }
        if let Some(profile) = computer.profile {
            print!("  profile {profile}");
        }
        if let Some(policy) = &computer.policy {
            print!("  {}", serde_json::to_string(policy)?);
        }
        println!();
        if let Some(error) = &computer.error {
            println!("  Error: {error}");
        }
    }
    if let Some(targets) = reviewed {
        let results: BTreeMap<_, _> = computers
            .iter()
            .map(|computer| (computer.id, computer))
            .collect();
        if results.len() != computers.len()
            || results.len() != targets.len()
            || targets.iter().any(|target| {
                results
                    .get(&target.id)
                    .is_none_or(|row| !row.matches_target(target))
            })
        {
            bail!(INCOMPLETE);
        }
        if !json && targets.is_empty() {
            println!("Updated the profile. No computers use it.");
        }
    }
    Ok(if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

pub(super) fn print(command: &FirewallCommand, answer: &Value, json: bool) -> Result<ExitCode> {
    if json {
        println!("{answer}");
    }
    match command {
        FirewallCommand::List => return print_computers(answer, json, None),
        FirewallCommand::Review(_) => {
            let review = Review::deserialize(answer).context(UNREADABLE)?;
            if !json {
                println!("{LIMITS}");
                println!("{}", serde_json::to_string(&review.policy)?);
                for warning in review.warnings {
                    let reason = match warning.kind {
                        WarningKind::Duplicate => "duplicates",
                        WarningKind::Shadowed => "is covered by",
                    };
                    println!(
                        "Rule {} {reason} rule {}.",
                        warning.rule + 1,
                        warning.covered_by + 1
                    );
                }
            }
        }
        FirewallCommand::Check { .. } => {
            let decision = Decision::deserialize(answer).context(UNREADABLE)?;
            if !json {
                let result = if decision.allowed {
                    "Allowed"
                } else {
                    "Blocked"
                };
                let reason = match decision.reason {
                    Reason::Offline => "offline policy",
                    Reason::ProtectedAddress => "protected address",
                    Reason::ManagedDns => "managed name resolution",
                    Reason::DeniedHost => "denied host",
                    Reason::Internet => "internet policy",
                    Reason::Rule => "matched rule",
                    Reason::NoMatchingRule => "no matching rule",
                };
                match decision.rule {
                    Some(index) => println!("{result}: {reason} {}.", index + 1),
                    None => println!("{result}: {reason}."),
                }
            }
        }
        FirewallCommand::CreateProfile { .. } | FirewallCommand::KeepProfile { .. } => {
            let profile = Profile::deserialize(answer).context(UNREADABLE)?;
            if !json {
                profile.print()?;
            }
        }
        FirewallCommand::DeleteProfile { profile, .. } => {
            if !answer.as_object().is_some_and(|object| object.is_empty()) {
                bail!(UNREADABLE);
            }
            if !json {
                println!("Deleted firewall profile {}.", profile.profile);
            }
        }
        FirewallCommand::Apply { target, .. }
        | FirewallCommand::Block(target)
        | FirewallCommand::Attach { target, .. } => {
            return print_computers(answer, json, Some(slice::from_ref(target)));
        }
        FirewallCommand::UpdateProfile { targets, .. } => {
            return print_computers(answer, json, Some(targets));
        }
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::process::ExitCode;

    use caudra_computer::registry::FirewallAction;
    use clap::Error as CliError;
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{
        DUPLICATE_TARGET, INCOMPLETE, LIVE, LOCAL_SOURCE, NEXT_START, Profile, UNKNOWN, print,
        request,
    };
    use crate::cli::{Cli, Command, ComputerAction, FirewallCommand};

    const ID: &str = "pc_01m232df0he19brhpvqh0g0vnj";
    const HUB: &str = "node_hub";
    const HUB_PROFILE: &str = "fwp_01m232df0he19brhpvqh0g0vnj";
    const HUB_COPY: &str = "hub fwp_01m232df0he19brhpvqh0g0vnj";
    const DETACHED_COPY: &str = "detached fwp_01m232df0he19brhpvqh0g0vnj";
    const SECOND: &str = "pc_01m232df0he19brhpvqh0g0vnk";
    const FIRST_TARGET: &str = "pc_01m232df0he19brhpvqh0g0vnj:3:0";
    const SECOND_TARGET: &str = "pc_01m232df0he19brhpvqh0g0vnk:4:2";
    const UPDATE: &[&str] = &[
        "update-profile",
        "--profile",
        "7",
        "--profile-revision",
        "1",
        "--policy",
        "internet",
        "--target",
        FIRST_TARGET,
        "--target",
        SECOND_TARGET,
        "--confirm",
    ];
    const RECOVERY: &str = "Caudra blocked internet access instead.";

    fn parse(args: &[&str]) -> Result<FirewallCommand, CliError> {
        let args = ["caudra", "computer", "firewall"]
            .into_iter()
            .chain(args.iter().copied())
            .map(OsString::from);
        let Some(Command::Computer {
            action: ComputerAction::Firewall { action, .. },
            ..
        }) = Cli::parse_validated(args)?.command
        else {
            panic!("expected a firewall command");
        };
        Ok(action)
    }

    #[test_case(&["apply", ID, "--boot", "3", "--revision", "0", "--policy", "internet"]; "expansion")]
    #[test_case(&["attach", ID, "--boot", "3", "--revision", "0", "--profile", "7", "--profile-revision", "1"]; "attach")]
    #[test_case(&["update-profile", "--profile", "7", "--profile-revision", "1", "--policy", "offline", "--target", FIRST_TARGET]; "shared_edit")]
    #[test_case(&["delete-profile", "--profile", "7", "--profile-revision", "1"]; "delete")]
    fn edits_require_confirmation(args: &[&str]) {
        assert!(parse(args).is_err());
    }

    #[test_case(&["block", ID, "--boot", "3"]; "missing_revision")]
    #[test_case(&["block", ID, "--revision", "0"]; "missing_boot")]
    #[test_case(&["update-profile", "--profile", "7", "--profile-revision", "1", "--policy", "offline", "--target", ID, "--confirm"]; "id_alone")]
    fn rejects_incomplete_targets(args: &[&str]) {
        assert!(parse(args).is_err());
    }

    #[test]
    fn rejects_duplicate_targets_before_locking() {
        let mut args = UPDATE.to_vec();
        args.extend(["--target", FIRST_TARGET]);
        assert_eq!(
            request(&parse(&args).unwrap()).unwrap_err().to_string(),
            DUPLICATE_TARGET
        );
    }

    #[test]
    fn keep_profile_names_the_detached_copy_at_its_revision() {
        let command =
            parse(&["keep-profile", "--profile", "7", "--profile-revision", "2"]).unwrap();
        let FirewallAction::KeepProfile { profile, revision } = request(&command).unwrap() else {
            unreachable!()
        };
        assert_eq!((profile.get(), revision), (7, 2));
    }

    #[test]
    fn review_keeps_duplicate_rules_for_warnings() {
        let rule = json!({"destination":"example.org", "protocol":"tcp", "port":443});
        let policy = json!({"version":1,"mode":"restricted", "rules":[rule,rule]}).to_string();
        let command = parse(&["review", "--policy", &policy]).unwrap();
        let FirewallAction::Review { policy } = request(&command).unwrap() else {
            unreachable!()
        };
        assert_eq!(policy.normalize().unwrap().warnings.len(), 1);
    }

    #[test_case(LIVE, None, false, ExitCode::SUCCESS; "confirmed")]
    #[test_case(UNKNOWN, None, false, ExitCode::FAILURE; "unconfirmed")]
    #[test_case(LIVE, Some(RECOVERY), true, ExitCode::FAILURE; "saved_but_recovered")]
    #[test_case(UNKNOWN, Some(RECOVERY), true, ExitCode::FAILURE; "partial_json")]
    fn shared_edit_reports_every_outcome(
        status: &str,
        error: Option<&str>,
        json: bool,
        expected: ExitCode,
    ) {
        let answer = json!({"computers":[
            {"id":SECOND,"name":"second","status":status,"error":error,"boot":4,"revision":3},
            {"id":ID,"name":"first","status":NEXT_START,"boot":3,"revision":1}
        ]});
        assert_eq!(
            print(&parse(UPDATE).unwrap(), &answer, json).unwrap(),
            expected
        );
    }

    #[test_case(Value::Null, LOCAL_SOURCE ; "older_machine")]
    #[test_case(json!({"kind":"local"}), LOCAL_SOURCE ; "local")]
    #[test_case(json!({"kind":"hub","hub":HUB,"tenure":"tenure","profile":HUB_PROFILE}), HUB_COPY ; "hub_copy")]
    #[test_case(json!({"kind":"detached","hub":HUB,"profile":HUB_PROFILE}), DETACHED_COPY ; "detached")]
    fn listing_names_each_profiles_source(source: Value, expected: &str) {
        let profile: Profile = serde_json::from_value(json!({
            "id":7,"name":"dev","revision":1,"policy":{"version":1,"mode":"offline"},"source":source
        }))
        .unwrap();
        assert_eq!(profile.source_text(), expected);
    }

    #[test_case(json!([{"id":ID,"name":"first","status":LIVE,"boot":3,"revision":1}]); "missing_computer")]
    #[test_case(json!([{"id":ID,"name":"first","status":LIVE,"boot":3,"revision":1},{"id":SECOND,"name":"second","status":LIVE,"boot":5,"revision":3}]); "wrong_boot")]
    fn incomplete_results_are_not_success(computers: Value) {
        let answer = json!({"computers":computers});
        assert_eq!(
            print(&parse(UPDATE).unwrap(), &answer, true)
                .unwrap_err()
                .to_string(),
            INCOMPLETE
        );
    }
}
