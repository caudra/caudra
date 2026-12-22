//! What `caudra serve firewall` asks the running server about the firewall profiles it keeps for
//! the machines it manages, and the lines it prints.

use std::collections::BTreeMap;

use caudra_computer::firewall::Policy;
use caudra_storage::computers::FirewallProfileId;
use caudra_storage::id::ComputerId;
use http::Method;
use serde::{Deserialize, Serialize};

use super::NodeView;
use super::command::unavailable;
use super::hub_assignments::{
    FirewallAssignment, HUB_ASSIGNMENTS_PATH, Outcome, Resource, UNKNOWN_FIREWALL_PROFILE_KIND,
};
use super::hub_firewall::{
    HUB_FIREWALL_IMPORT_PATH, HUB_FIREWALL_PATH, HUB_FIREWALL_PROFILES_PATH, Holder, HolderStatus,
    HubFirewallProfile, HubFirewallReply, ListedProfile, NodeFirewalls,
};
use crate::ServeError;
use crate::client::Client;
use crate::computers::FIREWALLS_PATH;
use crate::instance::{REQUEST_TIMEOUT, Running};
use crate::node::{NODES_PREFIX, SELF_NODE};

pub const NO_HUB_PROFILES_LINE: &str = "The hub keeps no firewall profiles. Create one with: caudra serve firewall create NAME --policy POLICY";
const THIS_HUB: &str = "this hub";
const ALL_MACHINES: &str = "all machines";
const NO_MACHINES: &str = "given to no machine";
const KEPT_ACCESS: &str =
    "Its computers keep the same access. Change it from now on with: caudra serve firewall edit";
const WIDENS: &str = "The new rules let computers reach more. Computers that use the profile now:";
const HELD_BACK: &str =
    "These machines held back the profile's rules until you review the computers that use it:";
const UNREPORTED: &str =
    "hasn't reported which computers use it. Any that do keep their access until you review them";
const LAST_REPORTED: &str = "offline. Computers that used the profile when it last reported";
const NO_FOLLOWERS: &str = "no computers";
const UNREVIEWED: &str = "held back: it gives computers nobody reviewed more access. Review them with: caudra serve firewall review";
const RETRYING: &str = "(retrying automatically)";
const ASSIGNED_TO_ALL: &str = "Assigned to all managed machines.";
const NOT_GIVEN_BACK: &str =
    "Its computers keep using the machine's own profile. Try giving it the hub's again with:";
const NEEDS_REVIEW: &str = "(needs review)";
const APPLY_NOW: &str = "Machines that hold it apply it now, and offline ones when they reconnect.";
const KEEP_DETACHED: &str = "Machines that held it keep its rules as a detached profile.";
const UNKNOWN_PROFILE: &str =
    "the hub no longer keeps this profile. List them with: caudra serve firewall list";

/// What a hub profile's rules are: a policy, or presets the hub expands, kept by name.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HubRules {
    Policy(Policy),
    Presets(String),
}

/// A change to a hub profile: what it is named, its rules, and whether every machine gets it.
#[derive(Debug, Default, Serialize)]
pub struct HubProfileEdit {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(flatten)]
    pub rules: Option<HubRules>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub all_nodes: Option<bool>,
    /// The computers reviewed on each machine, which [`edit_hub_firewall`] takes from its
    /// review.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviewed: Option<BTreeMap<String, Vec<ComputerId>>>,
}

impl HubProfileEdit {
    /// Whether it changes nothing, so that saving it only lets computers a machine held back the
    /// rules for take them.
    pub fn reviews_only(&self) -> bool {
        self.name.is_none() && self.rules.is_none() && self.all_nodes.is_none()
    }
}

/// What a command prints, and whether a machine refused what it asked for, which fails the
/// command.
pub struct HubFirewallSaid {
    pub lines: String,
    pub refused: bool,
}

impl From<String> for HubFirewallSaid {
    fn from(lines: String) -> Self {
        Self {
            lines,
            refused: false,
        }
    }
}

/// What saving an edit does to computers, read with the hub's profiles at `revision`.
pub struct HubFirewallReview {
    /// On each machine that holds the profile, the computers whose access widens or that held
    /// back its rules until reviewed. `None` when no computer needs a review.
    pub preview: Option<String>,
    id: String,
    revision: String,
    reviewed: Option<BTreeMap<String, Vec<ComputerId>>>,
}

#[derive(Serialize)]
struct NewProfile<'a> {
    name: &'a str,
    #[serde(flatten)]
    rules: &'a HubRules,
    all_nodes: bool,
}

#[derive(Deserialize)]
struct Saved {
    profile: HubFirewallProfile,
    #[serde(default)]
    results: Vec<NodeResult>,
}

#[derive(Serialize)]
struct Import<'a> {
    node: &'a str,
    profile: FirewallProfileId,
    revision: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<&'a str>,
}

#[derive(Deserialize)]
struct Revision {
    revision: String,
}

#[derive(Serialize)]
struct Target<'a> {
    node: &'a str,
}

#[derive(Serialize)]
struct Change<'a> {
    resource: Resource,
    add: Vec<Target<'a>>,
    remove: Vec<Target<'a>>,
}

#[derive(Serialize)]
struct Changes<'a> {
    changes: [Change<'a>; 1],
}

#[derive(Deserialize)]
struct Assigned {
    #[serde(default)]
    results: Vec<NodeResult>,
}

#[derive(Deserialize)]
struct NodeResult {
    node: String,
    outcome: Outcome,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    code: Option<String>,
}

#[derive(Deserialize)]
struct Refusal {
    error: String,
}

/// What `caudra serve firewall list` prints: each hub profile, then each machine that holds it
/// and how far it is with it, or with `json` the hub's listing as it answered.
pub fn hub_firewall_lines(running: &Running, json: bool) -> Result<String, ServeError> {
    let client = Client::new()?;
    let listing = read(&client, running)?;
    if json {
        return to_json(&listing);
    }
    if listing.profiles.is_empty() {
        return Ok(NO_HUB_PROFILES_LINE.to_owned());
    }
    let labels = labels(&nodes(&client, running)?);
    Ok(listing
        .profiles
        .iter()
        .map(|listed| listed_lines(listed, &labels, false))
        .collect::<Vec<_>>()
        .join("\n"))
}

/// What `caudra serve firewall show` prints: hub profile `profile`, a name or id, with its rules,
/// and the computers each machine said took it, or with `json` the profile and its holders as
/// the hub listed them.
pub fn hub_firewall_profile_lines(
    running: &Running,
    profile: &str,
    json: bool,
) -> Result<String, ServeError> {
    let client = Client::new()?;
    let listing = read(&client, running)?;
    let listed = listed_profile(&listing, profile)?;
    if json {
        return to_json(listed);
    }
    Ok(listed_lines(
        listed,
        &labels(&nodes(&client, running)?),
        true,
    ))
}

/// Adds a hub profile, and answers what `caudra serve firewall create` prints.
pub fn create_hub_firewall(
    running: &Running,
    name: &str,
    rules: &HubRules,
    all_nodes: bool,
) -> Result<String, ServeError> {
    let saved: Saved = Client::new()?
        .json(
            &running.record,
            Method::POST,
            HUB_FIREWALL_PROFILES_PATH,
            Some(&NewProfile {
                name,
                rules,
                all_nodes,
            }),
            REQUEST_TIMEOUT,
        )
        .map_err(refused)?;
    let added = profile_line(&saved.profile);
    Ok(match all_nodes {
        true => format!("Added {added}. {ASSIGNED_TO_ALL}"),
        false => format!(
            "Added {added}. Give it to machines with: caudra serve firewall assign {} NODE...",
            saved.profile.id
        ),
    })
}

/// What saving `edit` of hub profile `profile`, a name or id, does to computers, as each machine
/// last said: with rules that let a computer reach more, every machine that holds it. An `edit`
/// that changes nothing reviews the machines that held back the profile's rules until reviewed.
pub fn review_hub_firewall(
    running: &Running,
    profile: &str,
    edit: &HubProfileEdit,
) -> Result<HubFirewallReview, ServeError> {
    let client = Client::new()?;
    let listing = read(&client, running)?;
    let listed = listed_profile(&listing, profile)?;
    let id = listed.profile.id.to_string();
    let next = match &edit.rules {
        Some(HubRules::Policy(policy)) => Some(policy.clone()),
        Some(HubRules::Presets(presets)) => Policy::from_presets(presets).ok(),
        None => None,
    };
    let widens = next.is_some_and(|next| listed.profile.policy.widens(&next).unwrap_or(true));
    let held: Vec<&Holder> = listed
        .holders
        .iter()
        .filter(|holder| {
            widens || (edit.reviews_only() && holder.status == HolderStatus::Unreviewed)
        })
        .collect();
    if held.is_empty() {
        return Ok(HubFirewallReview {
            preview: None,
            id,
            revision: listing.revision,
            reviewed: None,
        });
    }
    let labels = labels(&nodes(&client, running)?);
    let mut reviewed = match widens {
        true => BTreeMap::new(),
        false => listed.profile.reviewed.clone(),
    };
    let lines: Vec<String> = held
        .iter()
        .map(|holder| {
            reviewed.insert(
                holder.node.clone(),
                holder
                    .computers
                    .iter()
                    .map(|computer| computer.id)
                    .collect(),
            );
            let machine = machine(&holder.node, &labels);
            let names: Vec<&str> = holder
                .computers
                .iter()
                .map(|computer| computer.name.as_str())
                .collect();
            match (holder.reported_revision, names.is_empty(), holder.status) {
                (None, _, _) => format!("  {machine}: {UNREPORTED}"),
                (Some(_), true, _) => format!("  {machine}: {NO_FOLLOWERS}"),
                (Some(_), false, HolderStatus::Offline) => {
                    format!("  {machine}: {LAST_REPORTED}: {}", names.join(", "))
                }
                (Some(_), false, _) => format!("  {machine}: {}", names.join(", ")),
            }
        })
        .collect();
    let heading = if widens { WIDENS } else { HELD_BACK };
    Ok(HubFirewallReview {
        preview: Some(format!("{heading}\n{}", lines.join("\n"))),
        id,
        revision: listing.revision,
        reviewed: Some(reviewed),
    })
}

/// Saves `edit` of the hub profile `review` read, as it read the hub, with the computers it named
/// as reviewed, and answers what `caudra serve firewall edit` or `review` prints.
pub fn edit_hub_firewall(
    running: &Running,
    edit: HubProfileEdit,
    review: HubFirewallReview,
) -> Result<String, ServeError> {
    let edit = HubProfileEdit {
        reviewed: review.reviewed,
        ..edit
    };
    let saved: Saved = Client::new()?
        .json_at(
            &running.record,
            Method::PUT,
            &profile_path(&review.id),
            &review.revision,
            Some(&edit),
            REQUEST_TIMEOUT,
        )
        .map_err(refused)?;
    Ok(format!(
        "Saved {}. {APPLY_NOW}",
        profile_line(&saved.profile)
    ))
}

/// Deletes hub profile `profile`, a name or id, and answers what `caudra serve firewall remove`
/// prints.
pub fn remove_hub_firewall(running: &Running, profile: &str) -> Result<String, ServeError> {
    let client = Client::new()?;
    let listing = read(&client, running)?;
    let listed = listed_profile(&listing, profile)?;
    let held = !listed.holders.is_empty();
    let saved: Saved = client
        .json_at(
            &running.record,
            Method::DELETE,
            &profile_path(&listed.profile.id.to_string()),
            &listing.revision,
            None::<&()>,
            REQUEST_TIMEOUT,
        )
        .map_err(refused)?;
    let deleted = format!("Deleted {}.", saved.profile.name);
    Ok(match held {
        true => format!("{deleted} {KEEP_DETACHED}"),
        false => deleted,
    })
}

/// Gives hub profile `profile`, a name or id, to `nodes` or, unless `give`, takes it off them,
/// and answers what `caudra serve firewall assign` or `withdraw` prints: how it went on each.
pub fn assign_hub_firewall(
    running: &Running,
    profile: &str,
    nodes: &[String],
    give: bool,
) -> Result<HubFirewallSaid, ServeError> {
    let client = Client::new()?;
    let id = listed_profile(&read(&client, running)?, profile)?
        .profile
        .id
        .to_string();
    let read: Revision = client
        .json(
            &running.record,
            Method::GET,
            HUB_ASSIGNMENTS_PATH,
            None::<&()>,
            REQUEST_TIMEOUT,
        )
        .map_err(refused)?;
    let linked = self::nodes(&client, running)?;
    let nodes = nodes
        .iter()
        .map(|name| machine_id(&linked, name))
        .collect::<Result<Vec<_>, _>>()?;
    let targets = nodes.iter().map(|node| Target { node }).collect();
    let (add, remove) = if give {
        (targets, Vec::new())
    } else {
        (Vec::new(), targets)
    };
    let changes = Changes {
        changes: [Change {
            resource: Resource::FirewallProfile(FirewallAssignment { id }),
            add,
            remove,
        }],
    };
    let assigned: Assigned = client
        .json_at(
            &running.record,
            Method::POST,
            HUB_ASSIGNMENTS_PATH,
            &read.revision,
            Some(&changes),
            REQUEST_TIMEOUT,
        )
        .map_err(refused)?;
    let labels = labels(&linked);
    Ok(HubFirewallSaid {
        lines: assigned
            .results
            .iter()
            .map(|result| result_line(result, &labels))
            .collect::<Vec<_>>()
            .join("\n"),
        refused: assigned
            .results
            .iter()
            .any(|result| turned_down(result.outcome)),
    })
}

/// Moves machine `node`'s own profile `name` to the hub, named `rename` there when given, which
/// gives it back to that machine, and answers what `caudra serve firewall import` prints. When
/// the machine refuses the hub's, the hub keeps the profile and the machine its own.
pub fn import_hub_firewall(
    running: &Running,
    node: &str,
    name: &str,
    rename: Option<&str>,
) -> Result<HubFirewallSaid, ServeError> {
    let client = Client::new()?;
    let linked = nodes(&client, running)?;
    let labels = labels(&linked);
    let node = machine_id(&linked, node)?;
    let on_hub = rename.unwrap_or(name);
    if let Some(taken) = read(&client, running)?
        .profiles
        .iter()
        .find(|listed| listed.profile.name == on_hub)
    {
        return Err(ServeError::HubFirewallNameTaken {
            name: on_hub.to_owned(),
            id: taken.profile.id.to_string(),
        });
    }
    let listed: NodeFirewalls = client
        .json(
            &running.record,
            Method::GET,
            &format!("{NODES_PREFIX}{node}{FIREWALLS_PATH}"),
            None::<&()>,
            REQUEST_TIMEOUT,
        )
        .map_err(refused)?;
    let own = listed
        .profiles
        .into_iter()
        .find(|profile| profile.name == name && profile.is_local())
        .ok_or_else(|| ServeError::NoSuchMachineFirewallProfile {
            node: machine(&node, &labels),
            name: name.to_owned(),
        })?;
    let saved: Saved = client
        .json(
            &running.record,
            Method::POST,
            HUB_FIREWALL_IMPORT_PATH,
            Some(&Import {
                node: &node,
                profile: own.id,
                revision: own.revision,
                name: rename,
            }),
            REQUEST_TIMEOUT,
        )
        .map_err(refused)?;
    Ok(imported(name, &node, &saved, &labels))
}

/// What moving `node`'s profile `name` to the hub prints, as the hub `saved` it.
fn imported(
    name: &str,
    node: &str,
    saved: &Saved,
    labels: &BTreeMap<String, String>,
) -> HubFirewallSaid {
    let moved = format!(
        "Moved {name} to the hub as {}.",
        profile_line(&saved.profile)
    );
    let id = &saved.profile.id;
    match saved
        .results
        .iter()
        .find(|result| turned_down(result.outcome))
    {
        None => format!("{moved} {KEPT_ACCESS} {id}").into(),
        Some(result) => HubFirewallSaid {
            lines: format!(
                "{moved}\n{}\n{NOT_GIVEN_BACK} caudra serve firewall assign {id} {node}",
                result_line(result, labels)
            ),
            refused: true,
        },
    }
}

fn read(client: &Client, running: &Running) -> Result<HubFirewallReply, ServeError> {
    client
        .json(
            &running.record,
            Method::GET,
            HUB_FIREWALL_PATH,
            None::<&()>,
            REQUEST_TIMEOUT,
        )
        .map_err(refused)
}

fn nodes(client: &Client, running: &Running) -> Result<Vec<NodeView>, ServeError> {
    client
        .nodes(&running.record, REQUEST_TIMEOUT)
        .map_err(unavailable)
}

/// Each paired node's label, by id.
fn labels(nodes: &[NodeView]) -> BTreeMap<String, String> {
    nodes
        .iter()
        .map(|node| (node.id.clone(), node.label.clone()))
        .collect()
}

fn to_json(value: &impl Serialize) -> Result<String, ServeError> {
    serde_json::to_string_pretty(value).map_err(|error| ServeError::Io(error.into()))
}

fn profile_path(id: &str) -> String {
    format!("{HUB_FIREWALL_PROFILES_PATH}/{id}")
}

/// Machine `name` as the hub names it: `self` for the hub's own machine, else the id of the
/// linked machine of that id or label among `nodes`.
fn machine_id(nodes: &[NodeView], name: &str) -> Result<String, ServeError> {
    if name == SELF_NODE {
        return Ok(SELF_NODE.to_owned());
    }
    NodeView::find(nodes, name).map_err(|reason| ServeError::UnknownMachine { reason })
}

/// The error a refusal stands for: why linking is off, or what the hub said.
fn refused(error: ServeError) -> ServeError {
    match unavailable(error) {
        ServeError::Refused { said, status, pid } => match serde_json::from_str::<Refusal>(&said) {
            Ok(refusal) => ServeError::HubFirewallRefused {
                reason: refusal.error,
            },
            Err(_) => ServeError::Refused { pid, status, said },
        },
        error => error,
    }
}

/// Hub profile `profile` among `listing`'s, by its id or else its name.
fn listed_profile<'a>(
    listing: &'a HubFirewallReply,
    profile: &str,
) -> Result<&'a ListedProfile, ServeError> {
    let profiles = &listing.profiles;
    profiles
        .iter()
        .find(|listed| listed.profile.id.to_string() == profile)
        .or_else(|| {
            profiles
                .iter()
                .find(|listed| listed.profile.name == profile)
        })
        .ok_or_else(|| ServeError::NoSuchHubFirewallProfile {
            id: profile.to_owned(),
        })
}

/// Machine `node` by its label, with its id only when another machine has the same label.
fn machine(node: &str, labels: &BTreeMap<String, String>) -> String {
    if node == SELF_NODE {
        return THIS_HUB.to_owned();
    }
    match labels.get(node) {
        None => node.to_owned(),
        Some(label) if labels.values().filter(|other| *other == label).count() > 1 => {
            format!("{label} ({node})")
        }
        Some(label) => label.clone(),
    }
}

fn profile_line(profile: &HubFirewallProfile) -> String {
    let reach = if profile.all_nodes {
        format!("  {ALL_MACHINES}")
    } else {
        String::new()
    };
    format!(
        "{}  {}  revision {}{reach}",
        profile.id, profile.name, profile.revision
    )
}

fn listed_lines(listed: &ListedProfile, labels: &BTreeMap<String, String>, full: bool) -> String {
    let mut lines = vec![profile_line(&listed.profile)];
    if full {
        if let Some(presets) = &listed.profile.presets {
            lines.push(format!("  presets {presets}"));
        }
        lines.push(format!(
            "  {}",
            serde_json::to_string(&listed.profile.policy).unwrap_or_default()
        ));
    }
    if listed.holders.is_empty() {
        lines.push(format!("  {NO_MACHINES}"));
    }
    for holder in &listed.holders {
        lines.push(holder_line(holder, &listed.profile, labels));
        if full {
            lines.extend(holder.computers.iter().map(|computer| {
                let line = format!("    {}  {}", computer.name, computer.status);
                let line = match holder.unreviewed.contains(&computer.id) {
                    true => format!("{line} {NEEDS_REVIEW}"),
                    false => line,
                };
                match &computer.error {
                    Some(error) => format!("{line}: {error}"),
                    None => line,
                }
            }));
        }
    }
    lines.join("\n")
}

fn holder_line(
    holder: &Holder,
    profile: &HubFirewallProfile,
    labels: &BTreeMap<String, String>,
) -> String {
    let status = status_text(holder.status);
    let machine = machine(&holder.node, labels);
    match (&holder.reason, holder.status) {
        (Some(reason), HolderStatus::Failed) if holder.retrying => {
            format!("  {machine}: {status}: {reason} {RETRYING}")
        }
        (Some(reason), HolderStatus::Failed) => format!("  {machine}: {status}: {reason}"),
        (_, HolderStatus::Unreviewed) => format!("  {machine}: {status} {}", profile.id),
        _ => format!("  {machine}: {status}"),
    }
}

fn status_text(status: HolderStatus) -> &'static str {
    match status {
        HolderStatus::Applied => "applied",
        HolderStatus::Updating => "updating",
        HolderStatus::Offline => "pending (offline)",
        HolderStatus::Failed => "failed",
        HolderStatus::Unreviewed => UNREVIEWED,
    }
}

fn result_line(result: &NodeResult, labels: &BTreeMap<String, String>) -> String {
    let line = format!(
        "{}: {}",
        machine(&result.node, labels),
        outcome_text(result.outcome)
    );
    let code = result.code.as_deref().map(|code| match code {
        UNKNOWN_FIREWALL_PROFILE_KIND => UNKNOWN_PROFILE,
        code => code,
    });
    match result.reason.as_deref().or(code) {
        Some(said) => format!("{line}: {said}"),
        None => line,
    }
}

/// Whether a machine refused what the hub asked of it.
fn turned_down(outcome: Outcome) -> bool {
    matches!(outcome, Outcome::Refused | Outcome::Conflict)
}

fn outcome_text(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Assigned => "given",
        Outcome::AlreadyAssigned => "already had it",
        Outcome::Removed => "taken off",
        Outcome::NotAssigned => "did not have it",
        Outcome::Refused => "refused",
        Outcome::Conflict => "conflict",
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use caudra_computer::firewall::Policy;
    use caudra_storage::id::{ComputerId, HubFirewallProfileId};
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{
        HubFirewallReply, HubProfileEdit, HubRules, ListedProfile, NEEDS_REVIEW, NOT_GIVEN_BACK,
        Saved, imported, listed_lines, listed_profile, machine,
    };
    use crate::ServeError;

    const PRESETS: &str = "github@1";
    const NODE: &str = "node_laptop";
    const OTHER_NODE: &str = "node_desk";
    const LABEL: &str = "laptop";
    const PROFILE: &str = "python";
    const COMPUTER: &str = "dev";

    #[test_case(HubProfileEdit { all_nodes: Some(true), ..HubProfileEdit::default() }, json!({ "all_nodes": true }) ; "reach_only")]
    #[test_case(HubProfileEdit { rules: Some(HubRules::Presets(PRESETS.to_owned())), ..HubProfileEdit::default() }, json!({ "presets": PRESETS }) ; "presets")]
    fn an_edit_sends_only_what_it_changes(edit: HubProfileEdit, sent: Value) {
        assert_eq!(serde_json::to_value(&edit).unwrap(), sent);
    }

    #[test_case("assigned" => (false, false) ; "given_back")]
    #[test_case("refused" => (true, true) ; "refused")]
    #[test_case("conflict" => (true, true) ; "held_elsewhere")]
    fn a_move_the_machine_refuses_fails_and_says_how_to_retry(outcome: &str) -> (bool, bool) {
        let saved: Saved = serde_json::from_value(json!({
            "profile": {
                "id": HubFirewallProfileId::generate(),
                "name": PROFILE,
                "policy": Policy::offline(),
                "revision": 1,
                "digest": "d",
                "updated_ms": 1,
            },
            "results": [{ "node": NODE, "outcome": outcome, "reason": "busy" }],
        }))
        .unwrap();

        let said = imported(PROFILE, NODE, &saved, &BTreeMap::new());

        (said.refused, said.lines.contains(NOT_GIVEN_BACK))
    }

    #[test_case(true ; "held_back")]
    #[test_case(false ; "reviewed")]
    fn show_names_the_presets_and_marks_computers_that_need_a_review(held_back: bool) {
        let computer = ComputerId::generate();
        let unreviewed = if held_back {
            vec![computer]
        } else {
            Vec::new()
        };
        let listed: ListedProfile = serde_json::from_value(json!({
            "profile": {
                "id": HubFirewallProfileId::generate(),
                "name": PROFILE,
                "policy": Policy::from_presets(PRESETS).unwrap(),
                "presets": PRESETS,
                "revision": 1,
                "digest": "d",
                "updated_ms": 1,
            },
            "holders": [{
                "node": NODE, "assigned": true, "status": "unreviewed", "reported_revision": 1,
                "computers": [{ "id": computer, "name": COMPUTER, "status": "live" }],
                "unreviewed": unreviewed,
            }],
        }))
        .unwrap();

        let lines = listed_lines(&listed, &BTreeMap::new(), true);

        assert!(lines.contains(&format!("presets {PRESETS}")), "{lines}");
        assert_eq!(lines.contains(NEEDS_REVIEW), held_back, "{lines}");
    }

    #[test_case(false ; "by_its_name")]
    #[test_case(true ; "by_its_id")]
    fn a_hub_profile_is_found_by_name_or_id(by_id: bool) {
        let id = HubFirewallProfileId::generate();
        let listing: HubFirewallReply = serde_json::from_value(json!({
            "revision": "1",
            "profiles": [{
                "profile": {
                    "id": id, "name": PROFILE, "policy": Policy::offline(),
                    "revision": 1, "digest": "d", "updated_ms": 1,
                },
                "holders": [],
            }],
        }))
        .unwrap();
        let key = if by_id {
            id.to_string()
        } else {
            PROFILE.to_owned()
        };

        assert_eq!(listed_profile(&listing, &key).unwrap().profile.id, id);
        assert!(matches!(
            listed_profile(&listing, COMPUTER),
            Err(ServeError::NoSuchHubFirewallProfile { .. })
        ));
    }

    #[test_case(&[(NODE, LABEL)], LABEL ; "by_its_label")]
    #[test_case(&[(NODE, LABEL), (OTHER_NODE, LABEL)], "laptop (node_laptop)" ; "with_its_id_when_labels_clash")]
    #[test_case(&[], NODE ; "by_its_id_without_a_label")]
    fn a_machine_reads_as_its_label(nodes: &[(&str, &str)], expected: &str) {
        let labels: BTreeMap<String, String> = nodes
            .iter()
            .map(|(node, label)| ((*node).to_owned(), (*label).to_owned()))
            .collect();

        assert_eq!(machine(NODE, &labels), expected);
    }
}
