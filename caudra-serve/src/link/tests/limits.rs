//! The link limits across a link: the hub that manages a node sets them
//! through `manage/limits`, while remote control is paused too, the running
//! process applies them without a restart, and they hold every hub, the
//! managing one included. A node that no hub manages keeps its own.

use std::fs;
use std::path::PathBuf;

use caudra_config::LinkService;
use caudra_config::link_limits::{LimitsStore, LinkLimits};
use caudra_storage::StateDir;
use http::header::IF_MATCH;
use http::{Method, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;

use super::headless::{parts, state_dir};
use super::{HUB_LABEL, INSTANCES_FIELD, KIND_FIELD, POLICY_FIELD, Rig, eventually};
use crate::link::dial::LinkStore;
use crate::link::headless::{LinkedProcess, NodeParts, NodePolicy, pair_hub};
use crate::link::limits::{LimitDefaults, LimitsChange, change_limits};
use crate::link::registry::node_id;
use crate::link::routing::CONTROL_PAUSED;
use crate::manage::limits::LIMITS_PATH;
use crate::node::{NODES_PREFIX, NOT_SERVED};
use crate::terminal::TERMINALS_PATH;
use crate::test_server::{Reply, private_dir};

const ROOT_DIRECTORY: &str = "root";
const REVISION_FIELD: &str = "revision";
const SOURCE_FIELD: &str = "source";
const EFFECTIVE_FIELD: &str = "effective";
const OWN_FIELD: &str = "own";
const MANAGED_FIELD: &str = "managed";
const SERVICES_FIELD: &str = "services";
const MODE_FIELD: &str = "max_permission_mode";
const ALLOW_NEW_FIELD: &str = "allow_new_sessions";
const OWN_SOURCE: &str = "own";
const MANAGED_SOURCE: &str = "managed";
const WORKBENCH: &str = "workbench";
const TERMINAL: &str = "terminal";
const ASK: &str = "ask";
const NOT_MANAGING_KIND: &str = "not_managing";
const STALE_KIND: &str = "stale_revision";
const REVISION_REQUIRED_KIND: &str = "revision_required";
const NEVER_APPLIED: &str = "the running process never took the new link limits";
const ECHOES_INPUT: &str = "cat";

/// A process of a node paired with each rig it starts with, which that rig
/// manages when it is paired so, and whose own limits serve only the
/// workbench and terminals.
struct LimitedNode {
    process: LinkedProcess,
    id: String,
    root: PathBuf,
    state: TempDir,
}

impl LimitedNode {
    fn start(rigs: &[(&Rig, bool)]) -> Self {
        let state = private_dir();
        let root = state.path().canonicalize().unwrap().join(ROOT_DIRECTORY);
        fs::create_dir_all(&root).unwrap();
        let storage = state_dir(&state);
        let store = LinkStore::open(storage.persistent_path()).unwrap();
        for (rig, manage) in rigs {
            pair_hub(&store, &rig.invite(), Some(HUB_LABEL), *manage).unwrap();
        }
        store.limits().unwrap().set_own(None, own_limits()).unwrap();
        let id = node_id(store.identity().public());
        let defaults = LimitDefaults {
            allow_new_sessions: true,
            roots: vec![root.clone()],
            replace_roots: false,
        };
        let process = LinkedProcess::tui(
            store,
            NodeParts {
                policy: store_policy(&storage, &defaults).into(),
                limits: Some(defaults),
                ..parts(&storage, &root, LinkService::ALL.into(), false)
            },
        )
        .unwrap();
        for (rig, _) in rigs {
            rig.until_online(&id, true);
        }
        Self {
            process,
            id,
            root,
            state,
        }
    }

    fn path(&self, path: &str) -> String {
        format!("{NODES_PREFIX}{}{path}", self.id)
    }

    fn store(&self) -> LimitsStore {
        LimitsStore::open(&self.state.path().canonicalize().unwrap()).unwrap()
    }

    fn read(&self, rig: &Rig) -> Value {
        let reply = rig.send(Method::GET, &self.path(LIMITS_PATH), None);
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        serde_json::from_str(&reply.body).unwrap()
    }

    fn write(&self, rig: &Rig, revision: Option<&str>, limits: Value) -> Reply {
        rig.hub
            .send(Method::PATCH, &self.path(LIMITS_PATH), |request| {
                let request = request
                    .bearer_auth(&rig.token)
                    .json(&json!({ "limits": limits }));
                match revision {
                    Some(revision) => request.header(IF_MATCH, format!("\"{revision}\"")),
                    None => request,
                }
            })
    }

    /// Waits until `rig` lists the process's policy as `done` says.
    fn until_listed(&self, rig: &Rig, done: impl Fn(&Value) -> bool) {
        eventually(NEVER_APPLIED, || {
            rig.node(&self.id)
                .is_some_and(|node| done(&node[INSTANCES_FIELD][0][POLICY_FIELD]))
        });
    }
}

fn own_limits() -> LinkLimits {
    LinkLimits {
        services: Some([LinkService::Workbench, LinkService::Terminal].into()),
        ..LinkLimits::default()
    }
}

fn store_policy(storage: &StateDir, defaults: &LimitDefaults) -> NodePolicy {
    LinkStore::open(storage.persistent_path())
        .unwrap()
        .node_policy(defaults)
        .unwrap()
}

fn hub_limits() -> Value {
    json!({ "services": [WORKBENCH], "max_permission_mode": ASK, "allow_new_sessions": false })
}

fn kind(reply: &Reply) -> Value {
    serde_json::from_str::<Value>(&reply.body).unwrap()[KIND_FIELD].clone()
}

/// The services a listed policy names, which it sorts by name.
fn served(policy: &Value) -> Vec<&str> {
    policy[SERVICES_FIELD]
        .as_array()
        .unwrap()
        .iter()
        .map(|service| service.as_str().unwrap())
        .collect()
}

#[test]
fn a_managed_node_takes_the_limits_its_hub_sets_without_a_restart() {
    let rig = Rig::start();
    let node = LimitedNode::start(&[(&rig, true)]);
    let before = node.read(&rig);
    assert_eq!(before[SOURCE_FIELD], OWN_SOURCE, "{before}");
    assert_eq!(before[EFFECTIVE_FIELD], before[OWN_FIELD]);
    assert_eq!(before[MANAGED_FIELD], Value::Null);
    node.until_listed(&rig, |policy| served(policy) == [TERMINAL, WORKBENCH]);

    let reply = node.write(&rig, before[REVISION_FIELD].as_str(), hub_limits());

    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let after: Value = serde_json::from_str(&reply.body).unwrap();
    assert_eq!(after[SOURCE_FIELD], MANAGED_SOURCE, "{after}");
    assert_eq!(after[EFFECTIVE_FIELD][SERVICES_FIELD], json!([WORKBENCH]));
    assert_eq!(after[OWN_FIELD], before[OWN_FIELD]);
    let policy = node.process.policy().snapshot().policy.clone();
    assert_eq!(
        policy.services,
        [LinkService::Workbench].into(),
        "the answering process applies the limits before it replies"
    );
    assert!(!policy.allow_new_sessions);
    node.until_listed(&rig, |policy| {
        served(policy) == [WORKBENCH]
            && policy[MODE_FIELD] == ASK
            && policy[ALLOW_NEW_FIELD] == false
    });
    let stored = node.store().load().unwrap();
    assert_eq!(stored.own, own_limits());
    assert!(stored.managed.is_some());
    node.process.disconnect().unwrap();
}

#[test]
fn a_node_paired_with_no_manage_keeps_its_own_limits() {
    let rig = Rig::start();
    let node = LimitedNode::start(&[(&rig, false)]);
    let revision = node.store().load().unwrap().revision.to_string();

    let reply = node.write(&rig, Some(&revision), hub_limits());

    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.body);
    assert_eq!(kind(&reply), NOT_MANAGING_KIND);
    let stored = node.store().load().unwrap();
    assert_eq!(stored.revision.to_string(), revision);
    assert_eq!(stored.managed, None);
    node.process.disconnect().unwrap();
}

#[test]
fn the_hub_manages_the_limits_while_remote_control_is_paused() {
    let rig = Rig::start();
    let node = LimitedNode::start(&[(&rig, true)]);
    node.process.policy().set_paused(true).unwrap();
    let workload = rig.send(
        Method::POST,
        &node.path(TERMINALS_PATH),
        Some(json!({ "cwd": node.root, "command": ECHOES_INPUT })),
    );
    assert_eq!(workload.status, StatusCode::FORBIDDEN, "{}", workload.body);
    assert!(workload.body.contains(CONTROL_PAUSED), "{}", workload.body);

    let read = node.read(&rig);
    let reply = node.write(&rig, read[REVISION_FIELD].as_str(), hub_limits());

    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let snapshot = node.process.policy().snapshot();
    assert!(snapshot.paused, "applying the limits keeps the pause");
    assert_eq!(snapshot.policy.services, [LinkService::Workbench].into());
    node.process.disconnect().unwrap();
}

#[test_case(true ; "a_stale_revision")]
#[test_case(false ; "no_revision")]
fn a_write_without_the_current_revision_is_refused(stale: bool) {
    let rig = Rig::start();
    let node = LimitedNode::start(&[(&rig, true)]);
    let read = node.read(&rig);
    let revision = read[REVISION_FIELD].as_str();
    assert_eq!(node.write(&rig, revision, json!({})).status, StatusCode::OK);

    let reply = node.write(&rig, revision.filter(|_| stale), hub_limits());

    let (status, expected) = if stale {
        (StatusCode::PRECONDITION_FAILED, STALE_KIND)
    } else {
        (StatusCode::PRECONDITION_REQUIRED, REVISION_REQUIRED_KIND)
    };
    assert_eq!(reply.status, status, "{}", reply.body);
    assert_eq!(kind(&reply), expected);
    assert_eq!(
        node.store().load().unwrap().managed.unwrap().limits,
        LinkLimits::default()
    );
    node.process.disconnect().unwrap();
}

/// A hub the node links to without managing it reaches only what the
/// managing hub's limits leave open, and cannot change them.
#[test]
fn the_limits_of_the_managing_hub_bound_every_other_hub() {
    let (managing, operational) = (Rig::start(), Rig::start());
    let node = LimitedNode::start(&[(&managing, true), (&operational, true)]);
    let read = node.read(&managing);
    let set = node.write(&managing, read[REVISION_FIELD].as_str(), hub_limits());
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    node.until_listed(&operational, |policy| served(policy) == [WORKBENCH]);

    let terminal = operational.send(
        Method::POST,
        &node.path(TERMINALS_PATH),
        Some(json!({ "cwd": node.root, "command": ECHOES_INPUT })),
    );
    let changed = node.write(&operational, read[REVISION_FIELD].as_str(), json!({}));

    assert_eq!(terminal.status, StatusCode::FORBIDDEN, "{}", terminal.body);
    assert!(terminal.body.contains(NOT_SERVED), "{}", terminal.body);
    assert_eq!(changed.status, StatusCode::FORBIDDEN, "{}", changed.body);
    assert_eq!(kind(&changed), NOT_MANAGING_KIND);
    node.process.disconnect().unwrap();
}

/// `caudra link limits` on a machine no hub manages reaches a process that
/// runs already, which reads the store again.
#[test]
fn a_running_process_follows_a_change_from_the_command_line() {
    let rig = Rig::start();
    let node = LimitedNode::start(&[(&rig, false)]);
    node.until_listed(&rig, |policy| served(policy) == [TERMINAL, WORKBENCH]);
    let command_line = LinkStore::open(node.state.path()).unwrap();

    change_limits(
        &command_line,
        LimitsChange {
            services: Some([LinkService::Workbench].into()),
            ..LimitsChange::default()
        },
    )
    .unwrap();

    node.until_listed(&rig, |policy| served(policy) == [WORKBENCH]);
    assert_eq!(
        node.process.policy().snapshot().policy.services,
        [LinkService::Workbench].into()
    );
    node.process.disconnect().unwrap();
}
