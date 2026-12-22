//! The hub's firewall profiles on the machines it manages: a profile given to a node reaches its
//! copy and the computers that follow it, an edit applies live, a node that was offline takes it
//! once it links again, a withdrawn profile or a hub that no longer manages the node leaves the
//! copy detached with its rules, and a node's own profile moves to the hub without being applied
//! again.

use std::fs;
use std::sync::Arc;

use caudra_agent::tools::native::computer::wire::TransferFirewall;
use caudra_computer::registry::{FIREWALL_PROTOCOL, FirewallAction};
use caudra_link::Management;
use http::header::IF_MATCH;
use http::{Method, StatusCode};
use serde_json::{Value, json};
use test_case::test_case;

use super::computers::{computing_node, created, json_of, start_transfer, transfer_result};
use super::hub_assignments::{ASSIGNED, change_now, nodes, outcome, outcomes};
use super::hub_provider_accounts::{etag, managed, tell_management};
use super::{Linked, Rig, eventually};
use crate::computers::transfers::PLAN;
use crate::computers::{ComputerService, FIREWALLS_PATH};
use crate::instance::SERVE_DIRECTORY;
use crate::link::LinkHub;
use crate::link::firewall_sync::settle_firewalls_always;
use crate::link::hub_firewall::{
    HUB_FIREWALL_IMPORT_PATH, HUB_FIREWALL_PATH, HUB_FIREWALL_PROFILE_PATH,
    HUB_FIREWALL_PROFILES_PATH,
};
use crate::node::SELF_NODE;
use crate::test_logs::capture_logs;
use crate::test_server::{Reply, self_path};

const PROFILE_NAME: &str = "Build hosts";
const OTHER_PROFILE_NAME: &str = "Hub only";
const LOCAL_PROFILE_NAME: &str = "Node's own";
const ID_PLACEHOLDER: &str = "{id}";
const HUB_FILE: &str = "hub-firewall-profiles.json";
const UNKNOWN_PRESETS: &str = "github@9";
const UNKNOWN_PRESET_REASON: &str = "unknown preset github@9";
const RESTRICTED: &str = "restricted";
const OFFLINE: &str = "offline";
const INTERNET: &str = "internet";
const LIVE: &str = "live";
const MOVE: &str = "move";
const MOVED: &str = "moved";
const APPLIED: &str = "applied";
const FAILED: &str = "failed";
const UNREVIEWED: &str = "unreviewed";
const OFFLINE_STATUS: &str = "offline";
const HUB_SOURCE: &str = "hub";
const DETACHED_SOURCE: &str = "detached";
const LOCAL_SOURCE: &str = "local";
const HUB_MANAGED: &str = "hub_managed";
const ASSIGNED_LINE: &str = "assigned hub firewall profile";
const WITHDREW_LINE: &str = "withdrew hub firewall profile";
const DETACHED_LINE: &str = "detached a hub firewall profile";
const NEVER_SYNCING: &str = "the node never opened its firewall channel";
const NEVER_STOPPED_SYNCING: &str = "the node's firewall channel never closed";
const NEVER_HELD: &str = "the hub never showed the holder as it should stand";
const NEVER_COPIED: &str = "the node never held the copy as it should";

fn offline() -> Value {
    json!({ "version": 1, "mode": OFFLINE, "rules": [] })
}

fn restricted() -> Value {
    json!({ "version": 1, "mode": RESTRICTED, "rules": [] })
}

fn internet() -> Value {
    json!({ "version": 1, "mode": INTERNET, "rules": [] })
}

fn links(rig: &Rig) -> Arc<LinkHub> {
    Arc::clone(rig.hub.server.links().unwrap())
}

/// A node with computers on the in-memory backend that the hub manages, once its firewall
/// channel is open, and those computers.
fn firewalled() -> (Linked, Arc<ComputerService>) {
    let (node, service) = computing_node();
    let linked = managed(node.with_store());
    until_syncing(&linked, true);
    (linked, service)
}

fn until_syncing(linked: &Linked, syncing: bool) {
    let links = links(&linked.rig);
    let what = match syncing {
        true => NEVER_SYNCING,
        false => NEVER_STOPPED_SYNCING,
    };
    eventually(what, || links.syncs_firewall(&linked.id) == syncing);
}

fn hub_listing(rig: &Rig) -> Reply {
    let reply = rig.send(Method::GET, HUB_FIREWALL_PATH, None);
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    reply
}

/// Adds a profile to the hub and answers its id.
fn add(rig: &Rig, name: &str, policy: Value, all_nodes: bool) -> String {
    let reply = rig.send(
        Method::POST,
        HUB_FIREWALL_PROFILES_PATH,
        Some(json!({ "name": name, "policy": policy, "all_nodes": all_nodes })),
    );
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
    json_of(&reply)["profile"]["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn profile_path(id: &str) -> String {
    HUB_FIREWALL_PROFILE_PATH.replace(ID_PLACEHOLDER, id)
}

/// Sends `method` to profile `id` at the revision the hub's profiles are at now.
fn at_now(rig: &Rig, method: Method, id: &str, body: Option<Value>) -> Reply {
    let revision = etag(&hub_listing(rig));
    let reply = rig.hub.send(method, &profile_path(id), |request| {
        let request = request.bearer_auth(&rig.token).header(IF_MATCH, revision);
        match body {
            Some(body) => request.json(&body),
            None => request,
        }
    });
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    reply
}

fn firewall_profile(id: &str) -> Value {
    json!({ "kind": "firewall_profile", "id": id })
}

fn give(rig: &Rig, id: &str, node: &str) -> Reply {
    change_now(
        rig,
        json!([{ "resource": firewall_profile(id), "add": nodes(&[node]) }]),
    )
}

fn take(rig: &Rig, id: &str, node: &str) -> Reply {
    change_now(
        rig,
        json!([{ "resource": firewall_profile(id), "remove": nodes(&[node]) }]),
    )
}

fn holder(rig: &Rig, id: &str, node: &str) -> Option<Value> {
    let listing = json_of(&hub_listing(rig));
    let profile = listing["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|listed| listed["profile"]["id"] == id)?;
    profile["holders"]
        .as_array()
        .unwrap()
        .iter()
        .find(|holder| holder["node"] == node)
        .cloned()
}

/// How `node` stands with profile `id` on the hub once it stands `status` at `revision`.
fn until_held(rig: &Rig, id: &str, node: &str, status: &str, revision: u64) -> Value {
    let mut found = None;
    eventually(NEVER_HELD, || {
        found = holder(rig, id, node)
            .filter(|held| held["status"] == status && held["reported_revision"] == revision);
        found.is_some()
    });
    found.unwrap()
}

fn node_firewalls(linked: &Linked) -> Value {
    let reply = linked
        .rig
        .send(Method::GET, &linked.path(FIREWALLS_PATH), None);
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    json_of(&reply)
}

/// The node's firewall listing, read on the node itself.
fn own_firewalls(linked: &Linked, service: &ComputerService) -> Value {
    linked.node.runtime.block_on(async {
        service
            .computers()
            .await
            .unwrap()
            .firewall_action(FirewallAction::List)
            .await
            .unwrap()
    })
}

/// The node's profile whose source names hub profile `id`.
fn copy_in(listing: &Value, id: &str) -> Option<Value> {
    listing["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|profile| profile["source"]["profile"] == id)
        .cloned()
}

/// The node's copy of hub profile `id`, once its source is `source`.
fn until_copied(linked: &Linked, id: &str, source: &str) -> Value {
    let mut found = None;
    eventually(NEVER_COPIED, || {
        found =
            copy_in(&node_firewalls(linked), id).filter(|copy| copy["source"]["kind"] == source);
        found.is_some()
    });
    found.unwrap()
}

fn firewall_request(linked: &Linked, mut body: Value) -> Reply {
    body["protocol"] = json!(FIREWALL_PROTOCOL);
    linked
        .rig
        .send(Method::POST, &linked.path(FIREWALLS_PATH), Some(body))
}

/// How the node's computer `computer` stands with its firewall.
fn computer_view(linked: &Linked, computer: &Value) -> Value {
    node_firewalls(linked)["computers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|view| view["id"] == computer["id"])
        .cloned()
        .unwrap()
}

/// The firewall of the node's computer `computer` as it stands now, as a change names it.
fn target(linked: &Linked, computer: &Value) -> Value {
    let view = computer_view(linked, computer);
    json!({ "id": view["id"], "boot": view["boot"], "revision": view["revision"] })
}

/// Has the node's computer `computer` follow its profile `profile`.
fn attach(linked: &Linked, computer: &Value, profile: &Value) {
    let reply = firewall_request(
        linked,
        json!({
            "action": "attach", "target": target(linked, computer),
            "profile": profile["id"], "revision": profile["revision"],
        }),
    );
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
}

/// Asks the node to edit its profile `profile`, at `revision`, for its computer `computer`.
fn edit_on_node(linked: &Linked, profile: &Value, revision: &Value, computer: &Value) -> Reply {
    firewall_request(
        linked,
        json!({
            "action": "update_profile", "profile": profile["id"], "revision": revision,
            "targets": [target(linked, computer)], "policy": restricted(),
        }),
    )
}

/// A node holding a copy of a hub profile that its computer follows, and that copy's hub
/// profile id.
fn following() -> (Linked, Arc<ComputerService>, String, Value) {
    let (linked, service) = firewalled();
    let rig = &linked.rig;
    let id = add(rig, PROFILE_NAME, offline(), false);
    let computer = created(&linked);
    give(rig, &id, &linked.id);
    until_held(rig, &id, &linked.id, APPLIED, 1);
    let copy = until_copied(&linked, &id, HUB_SOURCE);
    attach(&linked, &computer, &copy);
    (linked, service, id, computer)
}

#[test]
fn a_given_profile_reaches_the_node_and_an_edit_applies_live() {
    let logs = capture_logs();
    let (linked, _service) = firewalled();
    let rig = &linked.rig;
    let id = add(rig, PROFILE_NAME, offline(), false);
    let computer = created(&linked);

    let given = give(rig, &id, &linked.id);

    assert_eq!(outcomes(&given), [outcome(&linked.id, ASSIGNED, None)]);
    let held = until_held(rig, &id, &linked.id, APPLIED, 1);
    assert_eq!(held["assigned"], true);
    let copy = until_copied(&linked, &id, HUB_SOURCE);
    assert_eq!(copy["name"], PROFILE_NAME);
    assert_eq!(copy["policy"]["mode"], OFFLINE);
    let text = logs.text();
    assert!(text.contains(ASSIGNED_LINE), "{text}");
    assert!(text.contains(&id), "{text}");
    attach(&linked, &computer, &copy);
    let edit = edit_on_node(&linked, &copy, &copy["revision"], &computer);
    assert_eq!(edit.status, StatusCode::CONFLICT, "{}", edit.body);
    assert_eq!(json_of(&edit)["reason"], HUB_MANAGED);
    let kept = firewall_request(
        &linked,
        json!({ "action": "keep_profile", "profile": copy["id"], "revision": copy["revision"] }),
    );
    assert_eq!(kept.status, StatusCode::CONFLICT, "{}", kept.body);
    assert_eq!(json_of(&kept)["reason"], HUB_MANAGED);

    at_now(
        rig,
        Method::PUT,
        &id,
        Some(json!({ "policy": restricted() })),
    );

    let held = until_held(rig, &id, &linked.id, APPLIED, 2);
    assert_eq!(held["computers"][0]["id"], computer["id"]);
    assert_eq!(held["computers"][0]["status"], LIVE);
    let view = computer_view(&linked, &computer);
    assert_eq!(view["policy"]["mode"], RESTRICTED);
    assert_eq!(view["profile"], copy["id"]);
    assert_eq!(view["status"], LIVE);
}

/// An edit that lets the node's computer reach more waits on the node until a save names that
/// computer as reviewed.
#[test]
fn a_wider_edit_waits_until_the_computers_that_take_it_are_reviewed() {
    let (linked, _service, id, computer) = following();
    let rig = &linked.rig;

    at_now(rig, Method::PUT, &id, Some(json!({ "policy": internet() })));

    let held = until_held(rig, &id, &linked.id, UNREVIEWED, 2);
    assert_eq!(held["computers"][0]["id"], computer["id"]);
    assert_eq!(held["unreviewed"], json!([computer["id"]]));
    assert_eq!(computer_view(&linked, &computer)["policy"]["mode"], OFFLINE);
    let reviewed = json!({ linked.id.as_str(): [computer["id"]] });
    at_now(rig, Method::PUT, &id, Some(json!({ "reviewed": reviewed })));
    until_held(rig, &id, &linked.id, APPLIED, 3);
    assert_eq!(
        computer_view(&linked, &computer)["policy"]["mode"],
        INTERNET
    );
}

/// A node that drops its link keeps its copy as it was, shows as offline, and takes the edit
/// made meanwhile once it links again.
#[test]
fn a_node_takes_an_edit_made_while_it_was_offline_once_it_links_again() {
    let (linked, service, id, computer) = following();
    let rig = &linked.rig;
    linked.open.lose();
    rig.until_online(&linked.id, false);
    until_syncing(&linked, false);

    at_now(
        rig,
        Method::PUT,
        &id,
        Some(json!({ "policy": restricted() })),
    );

    let held = until_held(rig, &id, &linked.id, OFFLINE_STATUS, 1);
    assert_eq!(held["assigned"], true);
    let kept = copy_in(&own_firewalls(&linked, &service), &id).unwrap();
    assert_eq!(kept["source"]["kind"], HUB_SOURCE);
    assert_eq!(kept["policy"]["mode"], OFFLINE);

    let _open = linked.node.reconnect(&rig.hub).unwrap();
    rig.until_online(&linked.id, true);

    until_held(rig, &id, &linked.id, APPLIED, 2);
    let view = computer_view(&linked, &computer);
    assert_eq!(view["policy"]["mode"], RESTRICTED);
    assert_eq!(view["status"], LIVE);
}

#[derive(Clone, Copy, Debug)]
enum Loss {
    Withdrawn,
    Removed,
    Unmanaged,
}

/// A copy the hub no longer gives the node detaches: it keeps its rules, and the computers that
/// follow it keep theirs, until the node keeps it as a profile of its own.
#[test_case(Loss::Withdrawn ; "withdrawn")]
#[test_case(Loss::Removed ; "removed")]
#[test_case(Loss::Unmanaged ; "unmanaged")]
fn a_copy_the_hub_no_longer_gives_detaches_and_keeps_its_rules(loss: Loss) {
    let logs = capture_logs();
    let (linked, _service, id, computer) = following();
    let rig = &linked.rig;
    let before = computer_view(&linked, &computer);

    match loss {
        Loss::Withdrawn => {
            take(rig, &id, &linked.id);
        }
        Loss::Removed => {
            let removed = at_now(rig, Method::DELETE, &id, None);
            assert_eq!(json_of(&removed)["profile"]["id"], id);
        }
        Loss::Unmanaged => {
            tell_management(rig, &linked.node, &linked.open, Management::Operational);
            until_syncing(&linked, false);
        }
    }

    let detached = until_copied(&linked, &id, DETACHED_SOURCE);
    assert_eq!(detached["policy"]["mode"], OFFLINE);
    assert_eq!(computer_view(&linked, &computer), before);
    let text = logs.text();
    assert!(text.contains(DETACHED_LINE), "{text}");
    if !matches!(loss, Loss::Unmanaged) {
        assert!(text.contains(WITHDREW_LINE), "{text}");
    }
    let kept = firewall_request(
        &linked,
        json!({ "action": "keep_profile", "profile": detached["id"], "revision": detached["revision"] }),
    );
    assert_eq!(kept.status, StatusCode::OK, "{}", kept.body);
    assert_eq!(json_of(&kept)["source"]["kind"], LOCAL_SOURCE);
    let edit = edit_on_node(&linked, &detached, &json_of(&kept)["revision"], &computer);
    assert_eq!(edit.status, StatusCode::OK, "{}", edit.body);
}

/// A node that forgets its hub while unlinked detaches the hub's copies with no link to say so,
/// and keeps one as a profile of its own.
#[test]
fn forgetting_the_hub_while_unlinked_detaches_its_copies() {
    let (linked, service, id, computer) = following();
    let store = Arc::clone(linked.node.store.as_ref().unwrap());
    linked.node.runtime.spawn(settle_firewalls_always(
        Arc::clone(&store),
        Arc::clone(&service),
    ));
    linked.open.lose();
    linked.rig.until_online(&linked.id, false);
    let before = copy_in(&own_firewalls(&linked, &service), &id).unwrap();
    assert_eq!(before["source"]["kind"], HUB_SOURCE);

    let hub = store.pins().unwrap().remove(0).id;
    assert!(store.remove(&hub).unwrap());

    let mut detached = None;
    eventually(NEVER_COPIED, || {
        detached = copy_in(&own_firewalls(&linked, &service), &id)
            .filter(|copy| copy["source"]["kind"] == DETACHED_SOURCE);
        detached.is_some()
    });
    let detached = detached.unwrap();
    let kept = linked.node.runtime.block_on(async {
        service
            .mutate(move |computers| async move {
                Ok(computers
                    .firewall_action(FirewallAction::KeepProfile {
                        profile: serde_json::from_value(detached["id"].clone()).unwrap(),
                        revision: detached["revision"].as_u64().unwrap(),
                    })
                    .await?)
            })
            .await
            .unwrap()
    });
    assert_eq!(kept["source"]["kind"], LOCAL_SOURCE);
    let view = own_firewalls(&linked, &service)["computers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|view| view["id"] == computer["id"])
        .cloned()
        .unwrap();
    assert_eq!(view["profile"], kept["id"]);
}

/// A node's own profile moved to the hub stays the same profile on the node, its computers'
/// firewalls untouched, and is the hub's copy from then on.
#[test]
fn a_nodes_own_profile_moves_to_the_hub_without_being_applied_again() {
    let (linked, _service) = firewalled();
    let rig = &linked.rig;
    let computer = created(&linked);
    let made = firewall_request(
        &linked,
        json!({ "action": "create_profile", "name": LOCAL_PROFILE_NAME, "policy": restricted() }),
    );
    assert_eq!(made.status, StatusCode::OK, "{}", made.body);
    let own = json_of(&made);
    assert_eq!(own["source"]["kind"], LOCAL_SOURCE);
    attach(&linked, &computer, &own);
    let before = computer_view(&linked, &computer);
    let import = json!({ "node": linked.id, "profile": own["id"], "revision": own["revision"] });

    let stale = rig.send(
        Method::POST,
        HUB_FIREWALL_IMPORT_PATH,
        Some(json!({ "node": linked.id, "profile": own["id"], "revision": 0 })),
    );
    let moved = rig.send(Method::POST, HUB_FIREWALL_IMPORT_PATH, Some(import));

    assert_eq!(stale.status, StatusCode::CONFLICT, "{}", stale.body);
    assert_eq!(moved.status, StatusCode::CREATED, "{}", moved.body);
    let moved = json_of(&moved);
    assert_eq!(moved["profile"]["name"], LOCAL_PROFILE_NAME);
    assert_eq!(moved["results"][0]["node"], linked.id);
    assert_eq!(moved["results"][0]["outcome"], ASSIGNED);
    let id = moved["profile"]["id"].as_str().unwrap();
    until_held(rig, id, &linked.id, APPLIED, 1);
    let copy = until_copied(&linked, id, HUB_SOURCE);
    assert_eq!(copy["id"], own["id"]);
    assert_eq!(computer_view(&linked, &computer), before);
}

/// A profile of a preset version the node does not know fails there, and the node keeps no
/// copy of it.
#[test]
fn a_profile_of_a_preset_the_node_lacks_fails_there() {
    let (linked, _service) = firewalled();
    let rig = &linked.rig;
    let id = add(rig, PROFILE_NAME, offline(), false);
    let file = rig
        .hub
        .state_dir
        .persistent_path()
        .join(SERVE_DIRECTORY)
        .join(HUB_FILE);
    let mut stored: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    stored["profiles"][0]["presets"] = json!(UNKNOWN_PRESETS);
    fs::write(&file, serde_json::to_vec(&stored).unwrap()).unwrap();

    give(rig, &id, &linked.id);

    let held = until_held(rig, &id, &linked.id, FAILED, 1);
    assert_eq!(held["reason"], UNKNOWN_PRESET_REASON);
    assert!(copy_in(&node_firewalls(&linked), &id).is_none());
}

/// The hub's own machine takes a profile for all nodes and one given to it by name, and the
/// assignments show the one given by name as the hub's.
#[test]
fn the_hub_takes_a_profile_for_all_nodes_and_one_given_to_itself() {
    let (linked, _service) = firewalled();
    let rig = &linked.rig;
    let everywhere = add(rig, PROFILE_NAME, offline(), true);
    let own = add(rig, OTHER_PROFILE_NAME, restricted(), false);

    let given = give(rig, &own, SELF_NODE);

    assert_eq!(outcomes(&given), [outcome(SELF_NODE, ASSIGNED, None)]);
    assert_eq!(json_of(&given)["hub_firewall_profiles"], json!([own]));
    let on_node = until_held(rig, &everywhere, &linked.id, APPLIED, 1);
    assert_eq!(on_node["assigned"], false);
    let on_hub = until_held(rig, &everywhere, SELF_NODE, APPLIED, 1);
    assert_eq!(on_hub["assigned"], false);
    assert_eq!(
        until_held(rig, &own, SELF_NODE, APPLIED, 1)["assigned"],
        true
    );
    assert!(holder(rig, &own, &linked.id).is_none());
    until_copied(&linked, &everywhere, HUB_SOURCE);
    let own_listing = json_of(&rig.send(Method::GET, &self_path(FIREWALLS_PATH), None));
    assert!(copy_in(&own_listing, &own).is_some(), "{own_listing}");
    assert!(
        copy_in(&own_listing, &everywhere).is_some(),
        "{own_listing}"
    );
}

/// A computer moved to a machine that holds the same hub profile follows that machine's copy, and
/// one moved where the profile is not given takes its rules as its own, as the review says.
#[test_case(true ; "given_everywhere")]
#[test_case(false ; "given_to_the_node_only")]
fn a_moved_computer_follows_its_hub_profile_where_the_target_has_it(everywhere: bool) {
    let (linked, _service) = firewalled();
    let rig = &linked.rig;
    let id = add(rig, PROFILE_NAME, offline(), everywhere);
    let computer = created(&linked);
    if !everywhere {
        give(rig, &id, &linked.id);
    }
    until_held(rig, &id, &linked.id, APPLIED, 1);
    let copy = until_copied(&linked, &id, HUB_SOURCE);
    attach(&linked, &computer, &copy);
    if everywhere {
        until_held(rig, &id, SELF_NODE, APPLIED, 1);
    }
    let mut body = json!({
        "items": [{ "node": linked.id, "id": computer["id"] }], "to": SELF_NODE, "mode": MOVE,
    });

    let review = rig.send(Method::POST, PLAN, Some(body.clone()));

    assert_eq!(review.status, StatusCode::OK, "{}", review.body);
    let plan = json_of(&review);
    let mapped = &plan["items"][0]["target_firewall"];
    assert_eq!(
        mapped["destination"]["hub_profile"]["profile"] == id.as_str(),
        everywhere,
        "{plan}"
    );
    assert_eq!(mapped["reason"].is_string(), !everywhere, "{plan}");
    let read: TransferFirewall = serde_json::from_value(mapped.clone()).unwrap();
    assert_eq!(
        read.follows_hub_profile(),
        everywhere.then(|| copy["name"].as_str().unwrap()),
        "{plan}"
    );
    body["plan"] = plan;
    let result = transfer_result(&linked, &start_transfer(&linked, body));
    assert_eq!(result["status"], MOVED, "{result}");
    let listing = json_of(&rig.send(Method::GET, &self_path(FIREWALLS_PATH), None));
    let moved = listing["computers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|view| view["id"] == result["id"])
        .unwrap();
    let followed = copy_in(&listing, &id).map_or(Value::Null, |held| held["id"].clone());
    assert_eq!(moved["profile"], followed, "{listing}");
    assert_eq!(moved["policy"]["mode"], OFFLINE, "{listing}");
}
