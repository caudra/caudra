//! A managed node's project registry merged into its hub's over a link.

use std::sync::Arc;

use caudra_storage::project_identity::ProjectId;
use caudra_storage::project_registry::{
    Binding, BindingState, DecidedBy, Decision, Evidence, EvidenceKind, LOCAL_NODE, ProjectKind,
};
use caudra_storage::sessions::SessionDatabase;
use caudra_storage::{StateClass, StateDir};
use serde_json::json;

use super::hub_credentials::manage;
use super::{Linked, Rig, TestNode, eventually};
use crate::link::LinkHub;

const REMOTE: &str = "github.com/owner/repo";
const NAME: &str = "repo";
const LOCAL_ID: &str = "checkout";
const NEVER_MERGED: &str = "the node's project never merged into the hub's";
const NEVER_BOUND: &str = "the operator's binding never reached the node and back";
const NEVER_UNBOUND: &str = "the operator's unbinding never reached the node and back";

fn database(state: &StateDir) -> SessionDatabase {
    SessionDatabase::open_state(&state.for_class(StateClass::Persistent)).unwrap()
}

fn project_with_remote(state: &StateDir) -> ProjectId {
    let database = database(state);
    let registry = database.project_registry();
    let project = registry
        .create(NAME, ProjectKind::Git, LOCAL_NODE, false)
        .unwrap()
        .id;
    let remote = Evidence {
        kind: EvidenceKind::Remote,
        value: REMOTE.to_owned(),
    };
    registry
        .record_evidence(project, LOCAL_NODE, &[remote], 0)
        .unwrap();
    project
}

/// A folder of this machine's own user bound to `project`.
fn bound_folder(state: &StateDir, project: ProjectId) {
    let fingerprint = json!({
        "kind": "git",
        "remotes": [REMOTE],
        "preferred_remote": null,
        "roots": null,
        "trusted": true,
        "name": NAME,
        "packages": [],
    });
    database(state)
        .project_registry()
        .upsert_binding(&Binding {
            local_id: LOCAL_ID.to_owned(),
            decision: Decision {
                state: BindingState::Bound,
                project: Some(project),
                decided_by: Some(DecidedBy::Auto),
                candidates: Vec::new(),
            },
            fingerprint: fingerprint.to_string(),
            root: LOCAL_ID.to_owned(),
            fingerprinted_ms: 0,
            bound_ms: Some(0),
            last_seen_ms: 0,
        })
        .unwrap();
}

/// How the hub last heard of the node's folder.
fn reported(
    links: &LinkHub,
    node: &str,
) -> Option<(BindingState, Option<ProjectId>, Option<DecidedBy>)> {
    database(&links.store)
        .project_registry()
        .node_bindings(Some(node))
        .unwrap()
        .into_iter()
        .find(|folder| folder.local_id == LOCAL_ID)
        .map(|folder| {
            let decision = folder.decision;
            (decision.state, decision.project, decision.decided_by)
        })
}

/// The node's project merges into the hub's once the hub manages it, and
/// an operator's binding of the node's folder reaches the node, which
/// reports it back.
#[test]
fn a_managed_nodes_project_merges_into_the_hubs_and_takes_its_operators_binding() {
    let rig = Rig::start();
    let links: Arc<LinkHub> = Arc::clone(rig.hub.server.links().unwrap());
    let hub_project = project_with_remote(&links.store);
    let node = TestNode::local(Arc::default()).with_store();
    let node_state = StateDir::from_path(node.root().to_path_buf());
    let local = project_with_remote(&node_state);
    bound_folder(&node_state, local);
    let linked = Linked::around(rig, node);

    manage(&linked.rig, &linked.node, &linked.open);

    eventually(NEVER_MERGED, || {
        database(&node_state)
            .project_registry()
            .canonical(local)
            .unwrap()
            == hub_project
    });
    assert!(links.syncs_projects(&linked.id));

    assert!(
        links
            .bind_node_folder(&linked.id, LOCAL_ID, hub_project)
            .unwrap()
    );
    eventually(NEVER_BOUND, || {
        reported(&links, &linked.id)
            == Some((
                BindingState::Bound,
                Some(hub_project),
                Some(DecidedBy::Operator),
            ))
    });
    assert!(links.unbind_node_folder(&linked.id, LOCAL_ID));
    eventually(NEVER_UNBOUND, || {
        reported(&links, &linked.id)
            == Some((BindingState::Refused, None, Some(DecidedBy::Operator)))
    });
}
