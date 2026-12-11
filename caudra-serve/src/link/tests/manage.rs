//! Management across a link: the hub reaches a node's `manage/` routes only
//! while the node names it its managing hub, and the node checks its own
//! pin again for every request, whatever the hub believes.

use std::sync::Arc;

use caudra_link::Management;
use caudra_link::control::Message as ControlMessage;
use http::{Method, StatusCode};
use serde_json::Value;
use test_case::test_case;

use super::{
    ID_FIELD, KIND_FIELD, Linked, MANAGEMENT_FIELD, NODE_FIELD, OPERATIONAL, StatusStream,
    TestNode, eventually,
};
use crate::events::{NODE_EVENT, NODES_EVENT};
use crate::manage::CAPABILITIES_PATH;
use crate::manage::provider_accounts::PROVIDER_ACCOUNTS_PATH;
use crate::manage::settings::{SCHEMA_PATH, SETTINGS_PATH};
use crate::manage::usage::USAGE_PATH;
use crate::routes::NODE_OFFLINE;

const MANAGED_FIELD: &str = "managed";
const NO_MANAGE_FIELD: &str = "no_manage";
const NOT_MANAGING_KIND: &str = "not_managing";
const NEVER_TOLD_MANAGEMENT: &str = "the hub never heard whether it manages the node";
const MANAGING: &str = "managing";

/// A node linked to a hub, whose pin names that hub `pinned` and which
/// tells the hub `told`.
fn linked(pinned: Management, told: Management) -> Linked {
    linked_node(TestNode::local(Arc::default()), pinned, told)
}

/// [`linked`] for `node`.
fn linked_node(node: TestNode, pinned: Management, told: Management) -> Linked {
    let linked = Linked::start_with(node);
    let pin = linked.node.trust.list().unwrap().pop().unwrap();
    if pinned != pin.management {
        linked.node.trust.set_management(&pin.id, pinned).unwrap();
    }
    linked
        .open
        .link
        .control()
        .send(ControlMessage::Management {
            management: told,
            tenure: None,
        })
        .unwrap();
    eventually(NEVER_TOLD_MANAGEMENT, || {
        linked.rig.node(&linked.id).is_some_and(|node| {
            node[MANAGED_FIELD] == (told == Management::Managing)
                && node[NO_MANAGE_FIELD] == (told == Management::OptedOut)
        })
    });
    linked
}

fn kind(body: &str) -> Value {
    let refused: Value = serde_json::from_str(body).unwrap();
    refused[KIND_FIELD].clone()
}

#[test_case(CAPABILITIES_PATH ; "capabilities")]
#[test_case(PROVIDER_ACCOUNTS_PATH ; "provider_accounts")]
#[test_case(SCHEMA_PATH ; "settings_schema")]
#[test_case(SETTINGS_PATH ; "settings")]
fn the_managing_hub_reads_a_nodes_management(path: &str) {
    let linked = linked(Management::Managing, Management::Managing);

    let reply = linked.rig.send(Method::GET, &linked.path(path), None);

    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
}

#[test]
fn a_tui_serves_its_managing_hub_no_management() {
    let linked = linked_node(
        TestNode::serving_as_a_tui(Arc::default()),
        Management::Managing,
        Management::Managing,
    );

    let reply = linked
        .rig
        .send(Method::GET, &linked.path(CAPABILITIES_PATH), None);

    assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.body);
}

/// A node that was paired as another hub's, or with `--no-manage`, is
/// refused by the hub before any request leaves it.
#[test_case(Management::Operational, PROVIDER_ACCOUNTS_PATH ; "another_hub_manages_it")]
#[test_case(Management::OptedOut, PROVIDER_ACCOUNTS_PATH ; "paired_with_no_manage")]
#[test_case(Management::OptedOut, USAGE_PATH ; "usage_paired_with_no_manage")]
fn a_hub_the_node_does_not_name_managing_refuses_to_manage_it(management: Management, path: &str) {
    let linked = linked(management, management);

    let reply = linked.rig.send(Method::GET, &linked.path(path), None);

    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.body);
    assert_eq!(kind(&reply.body), NOT_MANAGING_KIND);
}

/// A hub told it manages a node whose own pin says otherwise reaches the
/// node, which refuses.
#[test_case(Method::GET, CAPABILITIES_PATH ; "capabilities")]
#[test_case(Method::PATCH, SETTINGS_PATH ; "a_settings_write")]
fn a_node_refuses_management_its_pin_never_handed_the_hub(method: Method, path: &str) {
    let linked = linked(Management::Operational, Management::Managing);

    let reply = linked.rig.send(method, &linked.path(path), None);

    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.body);
    assert_eq!(kind(&reply.body), NOT_MANAGING_KIND);
}

#[test]
fn managing_a_node_that_is_not_linked_says_so() {
    let linked = linked(Management::Managing, Management::Managing);
    let path = linked.path(PROVIDER_ACCOUNTS_PATH);
    let id = linked.id.clone();
    linked.node.lose(linked.open);
    linked.rig.until_online(&id, false);

    let reply = linked.rig.send(Method::GET, &path, None);

    assert_eq!(
        (reply.status, reply.body.as_str()),
        (StatusCode::SERVICE_UNAVAILABLE, NODE_OFFLINE)
    );
    let listed = linked.rig.node(&id).unwrap();
    assert_eq!(listed[ID_FIELD], id.as_str());
    assert_eq!(listed[MANAGED_FIELD], true, "{listed}");
}

/// A page learns from its event stream that a node handed this hub
/// management, so it reads the node's provider accounts without asking again.
#[test]
fn the_event_stream_tells_when_a_node_hands_the_hub_management() {
    let linked = linked(Management::Operational, Management::Operational);
    let mut stream = StatusStream::open(&linked.rig);
    let opened = stream.presence(&linked.rig, NODES_EVENT, &linked.id);
    assert_eq!(opened[MANAGEMENT_FIELD], OPERATIONAL, "{opened}");

    linked
        .open
        .link
        .control()
        .send(ControlMessage::Management {
            management: Management::Managing,
            tenure: None,
        })
        .unwrap();

    stream.until(&linked.rig, |event, told| {
        event == NODE_EVENT && told[NODE_FIELD] == linked.id && told[MANAGEMENT_FIELD] == MANAGING
    });
}
