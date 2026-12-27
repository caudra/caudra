//! A managed node's project registry merged into its hub's over a link, and
//! the hub's operator reading and deciding it through `/api/hub-projects`.

use std::sync::Arc;

use caudra_agent::projects::{self, operator};
use caudra_config::ProjectsConfig;
use caudra_link::Management;
use caudra_storage::project_identity::ProjectId;
use caudra_storage::project_registry::{
    Binding, BindingState, DecidedBy, Decision, Evidence, EvidenceKind, LOCAL_NODE, NodeBinding,
    ProjectKind,
};
use caudra_storage::sessions::SessionDatabase;
use caudra_storage::spaces::GENERAL;
use caudra_storage::{StateClass, StateDir};
use http::{Method, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::{test_case, test_matrix};

use super::hub_provider_accounts::{manage, tell_hub_management};
use super::{Linked, Rig, TestNode, eventually};
use crate::agents::REVISION_CONFLICT;
use crate::link::LinkHub;
use crate::link::hub_env::INVALID_BODY_KIND;
use crate::link::hub_projects::{
    GUESS_OUTDATED_KIND, HUB_PROJECTS_BIND_PATH, HUB_PROJECTS_MERGE_PATH, HUB_PROJECTS_PATH,
    HUB_PROJECTS_REVIEW_PATH, HUB_PROJECTS_SPLIT_PATH, HUB_PROJECTS_UNBIND_PATH,
    UNKNOWN_FOLDER_KIND, UNKNOWN_PROJECT_KIND,
};

const REMOTE: &str = "github.com/owner/repo";
const NAME: &str = "repo";
const RENAMED: &str = "billing";
const LOCAL_ID: &str = "checkout";
const UNKNOWN_LOCAL_ID: &str = "nowhere";
const OTHER_NODE: &str = "node-elsewhere";
const NODE_FOLDER: &str = "repo-on-a-node";
const NOT_MANAGING_KIND: &str = "not_managing";
const KIND_FIELD: &str = "kind";
const NEVER_MERGED: &str = "the node's project never merged into the hub's";
const NEVER_BOUND: &str = "the operator's binding never reached the node and back";
const NEVER_UNBOUND: &str = "the operator's unbinding never reached the node and back";
const NEVER_REPORTED: &str = "the node never reported its folder";
const NEVER_SPLIT: &str = "the node never bound its folder to the project split off";
const NEVER_SETTLED: &str = "the answer about the node's folder never reached the node";
const NEVER_SYNCED: &str = "the node never opened its projects channel";
const NEVER_ENDED: &str = "the hub kept the projects channel after management was withdrawn";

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
pub(super) fn bound_folder(state: &StateDir, project: ProjectId) {
    folder(state, LOCAL_ID, bound(project, DecidedBy::Auto));
}

fn bound(project: ProjectId, by: DecidedBy) -> Decision {
    Decision {
        state: BindingState::Bound,
        project: Some(project),
        decided_by: Some(by),
        candidates: Vec::new(),
    }
}

/// What is stored once the operator said whether a folder `belongs` to
/// `guess`.
fn answered(guess: ProjectId, belongs: bool) -> Decision {
    match belongs {
        true => bound(guess, DecidedBy::Operator),
        false => Decision {
            state: BindingState::Refused,
            project: None,
            decided_by: Some(DecidedBy::Operator),
            candidates: Vec::new(),
        },
    }
}

/// A folder of this machine's own user at `root`, where `decision` left it.
fn folder(state: &StateDir, root: &str, decision: Decision) {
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
            decision,
            fingerprint: fingerprint.to_string(),
            root: root.to_owned(),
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

/// The node's next look for itself comes only after this test gave up.
#[test]
fn a_hub_hears_at_once_of_the_folder_a_session_starts_in() {
    let (linked, node_state, _) = node_with_folder(DecidedBy::Auto);
    let links = hub_of(&linked.rig);
    let root = TempDir::new().unwrap();

    let config = ProjectsConfig::default();
    projects::resolve_session(&node_state, &config, root.path(), GENERAL);

    let binding = projects::status(&node_state, root.path()).unwrap();
    let local_id = binding.unwrap().local_id;
    eventually(NEVER_REPORTED, || {
        operator::node_folder(&links.store, &linked.id, &local_id).is_ok()
    });
}

/// The hub ends a node's projects channel once the node stops letting it
/// manage the node, even while the node keeps its end open.
#[test]
fn the_hub_ends_a_nodes_projects_channel_once_management_is_withdrawn() {
    let rig = Rig::start();
    let links = hub_of(&rig);
    let node = TestNode::local(Arc::default()).with_store();
    let linked = Linked::around(rig, node);
    manage(&linked.rig, &linked.node, &linked.open);
    eventually(NEVER_SYNCED, || links.syncs_projects(&linked.id));

    tell_hub_management(
        &linked.rig,
        &linked.node,
        &linked.open,
        Management::OptedOut,
    );

    eventually(NEVER_ENDED, || !links.syncs_projects(&linked.id));
}

fn hub_of(rig: &Rig) -> Arc<LinkHub> {
    Arc::clone(rig.hub.server.links().unwrap())
}

fn read(rig: &Rig, path: &str) -> Value {
    let reply = rig.send(Method::GET, path, None);
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    serde_json::from_str(&reply.body).unwrap()
}

/// The status and JSON body `body` sent to `path` answered, `Null` for none.
fn sent(rig: &Rig, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
    let reply = rig.send(method, path, Some(body));
    let answered = match reply.body.is_empty() {
        true => Value::Null,
        false => serde_json::from_str(&reply.body).unwrap(),
    };
    (reply.status, answered)
}

fn project_path(project: ProjectId) -> String {
    format!("{HUB_PROJECTS_PATH}/{project}")
}

fn decided(project: Option<ProjectId>) -> Value {
    json!({ "project": project })
}

fn project_of(answer: &Value) -> ProjectId {
    answer["project"].as_str().unwrap().parse().unwrap()
}

/// A folder of the hub's own machine, in a directory of its own.
fn own_folder(state: &StateDir, decision: Decision) -> TempDir {
    let root = TempDir::new().unwrap();
    folder(state, root.path().to_str().unwrap(), decision);
    root
}

fn own_binding(state: &StateDir) -> Decision {
    database(state)
        .project_registry()
        .binding(LOCAL_ID)
        .unwrap()
        .unwrap()
        .decision
}

#[test]
fn the_hub_lists_each_project_with_its_evidence_and_folders_on_every_machine() {
    let rig = Rig::start();
    let links = hub_of(&rig);
    let project = project_with_remote(&links.store);
    let root = own_folder(&links.store, bound(project, DecidedBy::Auto));
    database(&links.store)
        .project_registry()
        .upsert_node_binding(&NodeBinding {
            node: OTHER_NODE.to_owned(),
            local_id: LOCAL_ID.to_owned(),
            decision: bound(project, DecidedBy::Operator),
            display_path: NODE_FOLDER.to_owned(),
            updated_ms: 0,
        })
        .unwrap();

    let listed = read(&rig, HUB_PROJECTS_PATH);

    let listed = &listed["projects"][0];
    assert_eq!(listed["id"], json!(project));
    assert_eq!(listed["evidence"]["remotes"], json!([REMOTE]));
    assert_eq!(
        listed["folders"],
        json!([
            {
                "node": null,
                "managed": true,
                "local_id": LOCAL_ID,
                "path": root.path(),
                "state": "bound",
                "decided_by": "auto",
                "candidates": [],
            },
            {
                "node": OTHER_NODE,
                "label": OTHER_NODE,
                "managed": false,
                "local_id": LOCAL_ID,
                "path": NODE_FOLDER,
                "state": "bound",
                "decided_by": "operator",
                "candidates": [],
            },
        ])
    );
}

#[test]
fn an_edit_at_a_stale_revision_conflicts() {
    let rig = Rig::start();
    let project = project_with_remote(&hub_of(&rig).store);

    let (stale, refusal) = sent(
        &rig,
        Method::PATCH,
        &project_path(project),
        json!({ "name": RENAMED, "revision": 2 }),
    );
    let (edited, _) = sent(
        &rig,
        Method::PATCH,
        &project_path(project),
        json!({ "name": RENAMED, "revision": 1 }),
    );

    assert_eq!(stale, StatusCode::CONFLICT);
    assert_eq!(refusal[KIND_FIELD], REVISION_CONFLICT);
    assert_eq!(edited, StatusCode::NO_CONTENT);
    let listed = read(&rig, HUB_PROJECTS_PATH);
    assert_eq!(listed["projects"][0]["name"], RENAMED);
    assert_eq!(listed["projects"][0]["revision"], 2);
}

#[test]
fn a_delete_at_its_revision_refuses_every_project_for_its_folders() {
    let rig = Rig::start();
    let links = hub_of(&rig);
    let project = project_with_remote(&links.store);
    let _root = own_folder(&links.store, bound(project, DecidedBy::Auto));

    let (stale, _) = sent(
        &rig,
        Method::DELETE,
        &project_path(project),
        json!({ "revision": 2 }),
    );
    let (deleted, _) = sent(
        &rig,
        Method::DELETE,
        &project_path(project),
        json!({ "revision": 1 }),
    );

    assert_eq!(stale, StatusCode::CONFLICT);
    assert_eq!(deleted, StatusCode::NO_CONTENT);
    let listed = read(&rig, HUB_PROJECTS_PATH);
    assert_eq!(listed["projects"], json!([]));
    assert_eq!(listed["unbound"][0]["local_id"], LOCAL_ID);
    assert_eq!(listed["unbound"][0]["state"], "refused");
}

#[test]
fn projects_with_the_same_remote_are_offered_for_merging_and_merge() {
    let rig = Rig::start();
    let links = hub_of(&rig);
    let project = project_with_remote(&links.store);
    let fork = project_with_remote(&links.store);
    let _root = own_folder(&links.store, bound(fork, DecidedBy::Auto));

    let review = read(&rig, HUB_PROJECTS_REVIEW_PATH);
    let (merged, _) = sent(
        &rig,
        Method::POST,
        HUB_PROJECTS_MERGE_PATH,
        json!({ "from": fork, "into": project }),
    );

    let merges = review["merges"].as_array().unwrap();
    assert_eq!(merges.len(), 1, "{review}");
    let mut offered = [
        merges[0]["from"]["id"].clone(),
        merges[0]["into"]["id"].clone(),
    ];
    offered.sort_by_key(Value::to_string);
    let mut pair = [json!(project), json!(fork)];
    pair.sort_by_key(Value::to_string);
    assert_eq!(offered, pair);
    assert_eq!(merged, StatusCode::NO_CONTENT);
    let listed = read(&rig, HUB_PROJECTS_PATH);
    assert_eq!(listed["projects"].as_array().unwrap().len(), 1);
    assert_eq!(listed["projects"][0]["id"], json!(project));
    assert_eq!(listed["projects"][0]["aliases"], json!([fork]));
    assert_eq!(listed["projects"][0]["folders"][0]["local_id"], LOCAL_ID);
}

#[test]
fn a_folder_of_the_hubs_machine_binds_unbinds_and_splits_off() {
    let rig = Rig::start();
    let links = hub_of(&rig);
    let project = project_with_remote(&links.store);
    let suggested = Decision {
        state: BindingState::Suggested,
        project: None,
        decided_by: Some(DecidedBy::Auto),
        candidates: vec![project],
    };
    let root = own_folder(&links.store, suggested);
    let review = read(&rig, HUB_PROJECTS_REVIEW_PATH);

    let (bound_status, bound_answer) = sent(
        &rig,
        Method::POST,
        HUB_PROJECTS_BIND_PATH,
        json!({ "local_id": LOCAL_ID, "project": project }),
    );
    let after_bind = own_binding(&links.store);
    let (unbound_status, unbound_answer) = sent(
        &rig,
        Method::POST,
        HUB_PROJECTS_UNBIND_PATH,
        json!({ "local_id": LOCAL_ID }),
    );
    let unbound = read(&rig, HUB_PROJECTS_PATH)["unbound"].clone();
    let (split_status, split_answer) = sent(
        &rig,
        Method::POST,
        HUB_PROJECTS_SPLIT_PATH,
        json!({ "local_id": LOCAL_ID }),
    );

    assert_eq!(review["folders"][0]["local_id"], LOCAL_ID);
    assert_eq!(review["folders"][0]["candidates"][0]["id"], json!(project));
    assert_eq!(bound_status, StatusCode::OK);
    assert_eq!(bound_answer, decided(Some(project)));
    assert_eq!(after_bind, bound(project, DecidedBy::Operator));
    assert_eq!(unbound_status, StatusCode::OK);
    assert_eq!(unbound_answer, decided(None));
    assert_eq!(unbound[0]["local_id"], LOCAL_ID);
    assert_eq!(split_status, StatusCode::OK);
    let split = project_of(&split_answer);
    assert_ne!(split, project);
    assert_eq!(own_binding(&links.store), bound(split, DecidedBy::Operator));
    let listed = read(&rig, HUB_PROJECTS_PATH);
    let own = listed["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|listed| listed["id"] == json!(split))
        .unwrap();
    let name = root.path().file_name().unwrap().to_str().unwrap();
    assert_eq!(own["name"], name);
    assert_eq!(own["folders"][0]["local_id"], LOCAL_ID);
}

#[test_case(true, StatusCode::NOT_FOUND, UNKNOWN_FOLDER_KIND ; "an_unknown_folder")]
#[test_case(false, StatusCode::NOT_FOUND, UNKNOWN_PROJECT_KIND ; "an_unknown_project")]
fn binding_what_the_hub_does_not_know_is_refused(
    unknown_folder: bool,
    status: StatusCode,
    kind: &str,
) {
    let rig = Rig::start();
    let links = hub_of(&rig);
    let known = project_with_remote(&links.store);
    let _root = own_folder(&links.store, bound(known, DecidedBy::Auto));
    let (local_id, project) = match unknown_folder {
        true => (UNKNOWN_LOCAL_ID, known),
        false => (LOCAL_ID, ProjectId::generate()),
    };

    let (refused, refusal) = sent(
        &rig,
        Method::POST,
        HUB_PROJECTS_BIND_PATH,
        json!({ "local_id": local_id, "project": project }),
    );

    assert_eq!(refused, status);
    assert_eq!(refusal[KIND_FIELD], kind);
}

#[test]
fn reading_the_projects_takes_a_credential() {
    let rig = Rig::start();

    let reply = rig
        .hub
        .send(Method::GET, HUB_PROJECTS_PATH, |request| request);

    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
}

#[test]
fn deciding_a_folder_of_a_node_the_hub_does_not_manage_is_refused() {
    let linked = Linked::around(Rig::start(), TestNode::local(Arc::default()));
    let project = project_with_remote(&hub_of(&linked.rig).store);

    let (refused, refusal) = sent(
        &linked.rig,
        Method::POST,
        HUB_PROJECTS_BIND_PATH,
        json!({ "node": linked.id, "local_id": LOCAL_ID, "project": project }),
    );

    assert_eq!(refused, StatusCode::FORBIDDEN);
    assert_eq!(refusal[KIND_FIELD], NOT_MANAGING_KIND);
}

/// A node the hub manages, whose folder `by` bound to the project answered
/// beside it, once the hub heard of both.
fn node_with_folder(by: DecidedBy) -> (Linked, StateDir, ProjectId) {
    let rig = Rig::start();
    let links = hub_of(&rig);
    let node = TestNode::local(Arc::default()).with_store();
    let node_state = StateDir::from_path(node.root().to_path_buf());
    let project = project_with_remote(&node_state);
    folder(&node_state, LOCAL_ID, bound(project, by));
    let linked = Linked::around(rig, node);
    manage(&linked.rig, &linked.node, &linked.open);
    eventually(NEVER_REPORTED, || reported(&links, &linked.id).is_some());
    (linked, node_state, project)
}

/// Answers whether folder `local_id` `belongs` to `guess`.
fn answer_guess(
    rig: &Rig,
    node: Option<&str>,
    local_id: &str,
    guess: ProjectId,
    belongs: bool,
) -> (StatusCode, Value) {
    let mut body = json!({ "node": node, "local_id": local_id, "guess": guess });
    let path = match belongs {
        true => {
            body["project"] = json!(guess);
            HUB_PROJECTS_BIND_PATH
        }
        false => HUB_PROJECTS_UNBIND_PATH,
    };
    sent(rig, Method::POST, path, body)
}

/// What happened to the match of a folder between the question about it and
/// the answer.
#[derive(Clone, Copy)]
enum Since {
    Rematched,
    Confirmed,
}

impl Since {
    fn decided_by(self) -> DecidedBy {
        match self {
            Self::Rematched => DecidedBy::Auto,
            Self::Confirmed => DecidedBy::Operator,
        }
    }

    /// What was asked about a folder now bound to `project`.
    fn guess(self, project: ProjectId) -> ProjectId {
        match self {
            Self::Rematched => ProjectId::generate(),
            Self::Confirmed => project,
        }
    }
}

#[test_case(true ; "yes")]
#[test_case(false ; "no")]
fn an_answer_settles_a_folder_of_the_hubs_machine_while_the_guess_stands(belongs: bool) {
    let rig = Rig::start();
    let links = hub_of(&rig);
    let guess = project_with_remote(&links.store);
    let root = TempDir::new().unwrap();
    projects::bind(&links.store, root.path(), guess, DecidedBy::Auto).unwrap();
    let folder = || {
        projects::status(&links.store, root.path())
            .unwrap()
            .unwrap()
    };

    let (status, answer) = answer_guess(&rig, None, &folder().local_id, guess, belongs);

    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer, decided(belongs.then_some(guess)));
    assert_eq!(folder().decision, answered(guess, belongs));
}

#[test_matrix([true, false], [Since::Rematched, Since::Confirmed])]
fn an_answer_about_an_outdated_guess_changes_nothing_on_the_hubs_machine(
    belongs: bool,
    since: Since,
) {
    let rig = Rig::start();
    let links = hub_of(&rig);
    let project = project_with_remote(&links.store);
    let root = TempDir::new().unwrap();
    projects::bind(&links.store, root.path(), project, since.decided_by()).unwrap();
    let folder = || {
        projects::status(&links.store, root.path())
            .unwrap()
            .unwrap()
    };

    let guess = since.guess(project);
    let (status, refusal) = answer_guess(&rig, None, &folder().local_id, guess, belongs);

    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(refusal[KIND_FIELD], GUESS_OUTDATED_KIND);
    assert_eq!(folder().decision, bound(project, since.decided_by()));
}

#[test_case(true ; "yes")]
#[test_case(false ; "no")]
fn an_answer_settles_a_folder_of_a_node_while_the_guess_stands(belongs: bool) {
    let (linked, node_state, guess) = node_with_folder(DecidedBy::Auto);

    let (status, answer) = answer_guess(&linked.rig, Some(&linked.id), LOCAL_ID, guess, belongs);

    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer, decided(belongs.then_some(guess)));
    eventually(NEVER_SETTLED, || {
        own_binding(&node_state) == answered(guess, belongs)
    });
}

#[test_matrix([true, false], [Since::Rematched, Since::Confirmed])]
fn an_answer_about_an_outdated_guess_changes_nothing_on_a_node(belongs: bool, since: Since) {
    let (linked, _, project) = node_with_folder(since.decided_by());
    let links = hub_of(&linked.rig);
    let before = reported(&links, &linked.id);

    let guess = since.guess(project);
    let (status, refusal) = answer_guess(&linked.rig, Some(&linked.id), LOCAL_ID, guess, belongs);

    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(refusal[KIND_FIELD], GUESS_OUTDATED_KIND);
    assert_eq!(reported(&links, &linked.id), before);
}

#[test_case(
    HUB_PROJECTS_BIND_PATH,
    json!({ "local_id": LOCAL_ID, "project": ProjectId::generate(), "guess": ProjectId::generate() })
    ; "a_bind_to_another_project"
)]
#[test_case(
    HUB_PROJECTS_SPLIT_PATH,
    json!({ "local_id": LOCAL_ID, "guess": ProjectId::generate() })
    ; "a_split"
)]
fn a_choice_that_does_not_answer_its_guess_is_an_invalid_body(path: &str, body: Value) {
    let (refused, refusal) = sent(&Rig::start(), Method::POST, path, body);

    assert_eq!(refused, StatusCode::BAD_REQUEST);
    assert_eq!(refusal[KIND_FIELD], INVALID_BODY_KIND);
}

#[test]
fn a_managed_nodes_folder_splits_off_into_a_project_of_its_own() {
    let (linked, node_state, local) = node_with_folder(DecidedBy::Auto);
    let links = hub_of(&linked.rig);

    let (status, answer) = sent(
        &linked.rig,
        Method::POST,
        HUB_PROJECTS_SPLIT_PATH,
        json!({ "node": linked.id, "local_id": LOCAL_ID }),
    );

    assert_eq!(status, StatusCode::OK, "{answer}");
    let split = project_of(&answer);
    assert_ne!(split, local);
    eventually(NEVER_SPLIT, || {
        own_binding(&node_state).project == Some(split)
            && reported(&links, &linked.id)
                == Some((BindingState::Bound, Some(split), Some(DecidedBy::Operator)))
    });
}
