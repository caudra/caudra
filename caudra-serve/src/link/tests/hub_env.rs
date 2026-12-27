//! The shell variables and secrets the hub lends the nodes it manages:
//! several entries of one name, each node holding at most one of them, the
//! value leased into the node's memory and read again on the hub for each
//! lease, and gone from the node's shell commands once the hub takes it off.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use caudra_agent::lent_env::{HubLayer, LentStatus, OwnSource, Withheld};
use caudra_agent::secrets::scope::SpaceShellEnv;
use caudra_agent::shell_environment::{lent_rows, local_command_environment};
use caudra_config::config_file::CONFIG_VERSION;
use caudra_config::global_config_path;
use caudra_config::shell_env::ShellEnvConfig;
use caudra_config::spaces::SpaceContext;
use caudra_link::Management;
use caudra_link::control::{
    HUB_VARIABLE_DIGEST_CHARS, HubVariable, HubVariableKind, LeaseGrant, LeaseOutcome,
    REFUSED_VARIABLE_NAME, RefusedVariable,
};
use http::header::IF_MATCH;
use http::{Method, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;

use super::hub_assignments::{
    ASSIGNED, REFUSED, REMOVED, assignments, body, change_now, holding, nodes, outcome, outcomes,
};
use super::hub_provider_accounts::{etag, hub_id, leases, manage, managed, tell_management};
use super::{KIND_FIELD, Linked, OpenLink, Rig, TestNode, eventually, now_ms};
use crate::Access;
use crate::instance::SERVE_DIRECTORY;
use crate::link::LinkHub;
use crate::link::hub_assignments::{NODE_REFUSED_KIND, SWITCH_REFUSED_KIND};
use crate::link::hub_env::{
    CONFLICT_KIND, HOLDERS_CHANGED_KIND, INVALID_NAME_KIND, KIND_MISMATCH_KIND, NAME_CONFLICT_KIND,
    RESERVED_NAME_KIND, lend,
};
use crate::link::hub_leases::HubLeases;
use crate::link::hub_provider_accounts::{LEASE_NOT_LEASABLE, Refusals, lent_to};
use crate::link::lent_env::install_node_side;
use crate::manage::env::ENV_PATH;
use crate::test_logs::capture_logs;
use crate::test_server::{
    OWN_CONFIG_DONE, OWN_CONFIG_ENV, Reply, TestServer, in_own_config, self_path,
};

const HUB_ENV_PATH: &str = "/api/hub-env";
const ENTRIES_PATH: &str = "/api/hub-env/entries";
const HUB_USES_PATH: &str = "/api/hub-env/hub-uses/";
const REVEAL_PATH: &str = "/api/hub-env/reveal";
const HUB_USES_TEST: &str = "link::tests::hub_env::the_hub_uses_its_choice_or_skips_the_name";
const NAME: &str = "AWS_PROFILE";
const OTHER_NAME: &str = "DEPLOY_TOKEN";
const PROD: &str = "prod";
const STAGING: &str = "staging";
const PROD_VALUE: &str = "prod-readonly-canary";
const STAGING_VALUE: &str = "staging-canary";
const CONFIG_VALUE: &str = "config-canary";
const OWN_VALUE: &str = "own-canary";
const SECRET: &str = "sk-canary-lent-secret";
const REPLACED_SECRET: &str = "sk-canary-replaced-secret";
const FIRST_READ: &str = "first-read-canary";
const SECOND_READ: &str = "second-read-canary";
const REFERENCE_FILE: &str = "reference-value";
const RESERVED_NAME: &str = "PATH";
const INVALID_NAME: &str = "1NOT_A_NAME";
const VARIABLE: &str = "variable";
const SECRET_KIND: &str = "secret";
const CONFLICT: &str = "conflict";
const STORE_FILE: &str = "lent-env.json";
const ASSIGNMENTS_FILE: &str = "hub-provider-accounts.json";
const CONFIG_ENTRY_PREFIX: &str = "config:";
const KEEP_PATH: &str = "/api/hub-env/keep";
const UNSET_TEST: &str =
    "link::tests::hub_env::a_config_value_unset_on_the_hub_is_taken_off_its_holders";
const ELSEWHERE: &str = "another-node";
const NEVER_HELD: &str = "the node never held the value the hub lent";
const NEVER_DROPPED: &str = "the node kept the value the hub took off";
const NEVER_REFUSED: &str = "the hub never heard the node refuse the name";
const SHOWN_SECRET: &str = "a lent secret reached";
const LOGS: &str = "the logs";
const ANSWER: &str = "an answer of the hub";

/// One entry `POST /api/hub-env/entries` adds.
fn entry(name: &str, label: &str, kind: &str, value: &str, lend_to: &[&str]) -> Value {
    json!({ "name": name, "label": label, "kind": kind, "value": value, "lend_to": lend_to })
}

fn variable(id: &str) -> Value {
    json!({ "kind": "variable", "id": id })
}

fn read_env(rig: &Rig) -> Reply {
    let reply = rig.send(Method::GET, HUB_ENV_PATH, None);
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    reply
}

fn write(rig: &Rig, method: Method, path: &str, body: Value) -> Reply {
    let revision = etag(&read_env(rig));
    rig.hub.send(method, path, |request| {
        request
            .bearer_auth(&rig.token)
            .header(IF_MATCH, revision)
            .json(&body)
    })
}

/// Adds `added` and answers its id.
fn create(rig: &Rig, added: Value) -> (Reply, String) {
    let reply = write(rig, Method::POST, ENTRIES_PATH, added);
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
    let id = body(&reply)["entry"]["id"].as_str().unwrap().to_owned();
    (reply, id)
}

fn entry_path(id: &str) -> String {
    format!("{ENTRIES_PATH}/{id}")
}

/// The entry of `GET /api/hub-env` by id.
fn listed(page: &Reply, id: &str) -> Value {
    body(page)["names"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|name| name["entries"].as_array().unwrap().clone())
        .find(|entry| entry["id"] == id)
        .unwrap()
}

fn links(linked: &Linked) -> Arc<LinkHub> {
    Arc::clone(linked.rig.hub.server.links().unwrap())
}

fn node_leases(node: &TestNode) -> Arc<HubLeases> {
    Arc::clone(node.store.as_ref().unwrap().hub_leases())
}

/// The value the hub lends the node for `name` now.
fn held(leases: &HubLeases, name: &str) -> Option<String> {
    leases
        .lent_variables()
        .held
        .into_iter()
        .find(|variable| variable.entry.name == name)
        .map(|variable| variable.value.expose().to_owned())
}

/// What a local shell command of this process receives for `name`.
fn shell_value(config: &ShellEnvConfig, name: &str) -> Option<String> {
    local_command_environment(config, None)
        .into_iter()
        .find(|(variable, _)| variable == name)
        .map(|(_, value)| value.into_string().unwrap())
}

fn setting(name: &str, value: &str) -> ShellEnvConfig {
    ShellEnvConfig {
        set: BTreeMap::from([(name.to_owned(), value.to_owned())]),
        ..ShellEnvConfig::default()
    }
}

/// A second node the hub of `linked` manages, with leases of its own, and
/// its link.
fn second_node(linked: &Linked) -> (TestNode, OpenLink) {
    let second = TestNode::local(Arc::default()).with_store();
    let open = second.pair(&linked.rig.invite()).unwrap();
    manage(&linked.rig, &second, &open);
    (second, open)
}

/// Every file under `root`, read whole.
fn file_contents(root: &Path) -> Vec<(String, Vec<u8>)> {
    let mut contents = Vec::new();
    for entry in fs::read_dir(root).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            contents.extend(file_contents(&path));
        } else if let Ok(read) = fs::read(&path) {
            contents.push((path.display().to_string(), read));
        }
    }
    contents
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

fn serve_directory(rig: &Rig) -> PathBuf {
    rig.hub.state_dir.persistent_path().join(SERVE_DIRECTORY)
}

fn keep(rig: &Rig, kept: Value) -> Reply {
    rig.send(Method::POST, KEEP_PATH, Some(kept))
}

/// The digest the node holds `name`'s value by now.
fn held_digest(leases: &HubLeases, name: &str) -> Option<String> {
    leases
        .lent_variables()
        .held
        .into_iter()
        .find(|variable| variable.entry.name == name)
        .map(|variable| variable.digest)
}

/// Writes the hub's global config, which sets `NAME` to `CONFIG_VALUE`.
fn configure_hub() -> PathBuf {
    let config_file = global_config_path().unwrap();
    fs::create_dir_all(config_file.parent().unwrap()).unwrap();
    fs::write(
        &config_file,
        format!(
            "version = {CONFIG_VERSION}\n[agent.shell_env]\nset = {{ {NAME} = \"{CONFIG_VALUE}\" }}\n"
        ),
    )
    .unwrap();
    config_file
}

/// "prod" and "staging" share one name, and each node holds its own.
#[test]
fn two_entries_of_one_name_lend_each_node_its_own_value() {
    let linked = managed(TestNode::local(Arc::default()).with_store());
    let (second, _open) = second_node(&linked);

    let (_, prod) = create(
        &linked.rig,
        entry(NAME, PROD, VARIABLE, PROD_VALUE, &[&linked.id]),
    );
    let (_, staging) = create(
        &linked.rig,
        entry(NAME, STAGING, VARIABLE, STAGING_VALUE, &[&second.id()]),
    );

    let (first, other) = (leases(&linked), node_leases(&second));
    eventually(NEVER_HELD, || {
        held(&first, NAME).as_deref() == Some(PROD_VALUE)
            && held(&other, NAME).as_deref() == Some(STAGING_VALUE)
    });
    let page = read_env(&linked.rig);
    assert_eq!(listed(&page, &prod)["holders"], json!([linked.id]));
    assert_eq!(listed(&page, &staging)["holders"], json!([second.id()]));
    assert_eq!(listed(&page, &prod)["masked"], true);
    assert!(!page.body.contains(PROD_VALUE), "{}", page.body);
}

/// Giving a node an entry of a name it holds another of is refused for
/// that node, and taking the other off in the same change switches it.
#[test]
fn a_conflicting_assignment_is_refused_and_a_switch_is_atomic() {
    let linked = managed(TestNode::local(Arc::default()).with_store());
    let (_, prod) = create(
        &linked.rig,
        entry(NAME, PROD, VARIABLE, PROD_VALUE, &[&linked.id]),
    );
    let (_, staging) = create(
        &linked.rig,
        entry(NAME, STAGING, VARIABLE, STAGING_VALUE, &[]),
    );

    let refused = change_now(
        &linked.rig,
        json!([{ "resource": variable(&staging), "add": nodes(&[&linked.id]) }]),
    );

    assert_eq!(
        outcomes(&refused),
        [(
            linked.id.clone(),
            CONFLICT.to_owned(),
            Some(CONFLICT_KIND.to_owned())
        )]
    );
    assert_eq!(
        body(&refused)["results"][0]["held"],
        json!({ "id": prod, "label": PROD })
    );
    assert_eq!(holding(&refused, &linked.id)["variables"], json!([prod]));

    let switched = change_now(
        &linked.rig,
        json!([
            { "resource": variable(&staging), "add": nodes(&[&linked.id]) },
            { "resource": variable(&prod), "remove": nodes(&[&linked.id]) },
        ]),
    );

    assert_eq!(
        outcomes(&switched),
        [
            (linked.id.clone(), ASSIGNED.to_owned(), None),
            (linked.id.clone(), REMOVED.to_owned(), None),
        ]
    );
    assert_eq!(
        holding(&switched, &linked.id)["variables"],
        json!([staging])
    );
    let leases = leases(&linked);
    eventually(NEVER_HELD, || {
        held(&leases, NAME).as_deref() == Some(STAGING_VALUE)
    });
}

/// A new name that a holder of the entry holds another entry of is refused
/// with the nodes that hold both.
#[test]
fn renaming_an_entry_to_a_name_a_holder_holds_is_a_name_conflict() {
    let linked = managed(TestNode::local(Arc::default()));
    create(
        &linked.rig,
        entry(NAME, PROD, VARIABLE, PROD_VALUE, &[&linked.id]),
    );
    let (_, other) = create(
        &linked.rig,
        entry(OTHER_NAME, PROD, VARIABLE, STAGING_VALUE, &[&linked.id]),
    );

    let renamed = write(
        &linked.rig,
        Method::PATCH,
        &entry_path(&other),
        json!({ "name": NAME }),
    );

    assert_eq!(renamed.status, StatusCode::CONFLICT, "{}", renamed.body);
    assert_eq!(body(&renamed)[KIND_FIELD], NAME_CONFLICT_KIND);
    assert_eq!(body(&renamed)["nodes"], json!([linked.id]));
}

/// The hub reads a reference again for each lease, refuses one that reads
/// nothing, and a replaced secret reaches the node with its next lease.
#[test]
fn each_lease_reads_the_value_again_and_a_replaced_secret_reaches_the_node() {
    let linked = managed(TestNode::local(Arc::default()).with_store());
    let directory = TempDir::new().unwrap();
    let file = directory.path().join(REFERENCE_FILE);
    fs::write(&file, FIRST_READ).unwrap();
    let reference = format!("{{file:{}}}", file.display());
    let (_, referenced) = create(
        &linked.rig,
        entry(OTHER_NAME, PROD, VARIABLE, &reference, &[&linked.id]),
    );
    let links = links(&linked);
    let digest = lent_to(&links, &linked.id).ok().unwrap().variables[0]
        .digest
        .clone();
    let value = |outcome: LeaseOutcome| match outcome {
        LeaseOutcome::Granted {
            grant: LeaseGrant::Value { value },
            ..
        } => Some(value.expose().to_owned()),
        _ => None,
    };

    let first = value(lend(&links, &linked.id, &referenced, Some(&digest)));
    fs::write(&file, SECOND_READ).unwrap();
    let second = value(lend(&links, &linked.id, &referenced, Some(&digest)));
    fs::remove_file(&file).unwrap();
    let gone = lend(&links, &linked.id, &referenced, Some(&digest));

    assert_eq!(first.as_deref(), Some(FIRST_READ));
    assert_eq!(second.as_deref(), Some(SECOND_READ));
    assert!(
        matches!(&gone, LeaseOutcome::Refused { code } if code == LEASE_NOT_LEASABLE),
        "{gone:?}"
    );

    let (_, secret) = create(
        &linked.rig,
        entry(NAME, STAGING, SECRET_KIND, SECRET, &[&linked.id]),
    );
    let leases = leases(&linked);
    eventually(NEVER_HELD, || {
        held(&leases, NAME).as_deref() == Some(SECRET)
    });

    let replaced = write(
        &linked.rig,
        Method::PATCH,
        &entry_path(&secret),
        json!({ "value": REPLACED_SECRET }),
    );

    assert_eq!(replaced.status, StatusCode::OK, "{}", replaced.body);
    eventually(NEVER_HELD, || {
        held(&leases, NAME).as_deref() == Some(REPLACED_SECRET)
    });
}

#[derive(Debug)]
enum Removal {
    Unassign,
    Delete,
}

/// Taking an entry off the node or deleting it takes its value out of the
/// node's shell commands.
#[test_case(Removal::Unassign ; "unassign")]
#[test_case(Removal::Delete ; "delete")]
fn a_removed_entry_leaves_the_nodes_shell_commands(removal: Removal) {
    let linked = managed(TestNode::local(Arc::default()).with_store());
    let leases = leases(&linked);
    install_node_side(Arc::clone(&leases));
    let (_, prod) = create(
        &linked.rig,
        entry(NAME, PROD, VARIABLE, PROD_VALUE, &[&linked.id]),
    );
    let config = ShellEnvConfig::default();
    eventually(NEVER_HELD, || {
        shell_value(&config, NAME).as_deref() == Some(PROD_VALUE)
    });

    match removal {
        Removal::Unassign => {
            change_now(
                &linked.rig,
                json!([{ "resource": variable(&prod), "remove": nodes(&[&linked.id]) }]),
            );
        }
        Removal::Delete => {
            let deleted = write(&linked.rig, Method::DELETE, &entry_path(&prod), Value::Null);
            assert_eq!(deleted.status, StatusCode::OK, "{}", deleted.body);
            assert_eq!(body(&deleted)["withdrawn"][0]["outcome"], REMOVED);
        }
    }

    eventually(NEVER_DROPPED, || shell_value(&config, NAME).is_none());
}

/// The value goes with the link it came over, and with the hub's
/// management of the node.
#[test]
fn the_value_goes_with_the_link_and_the_management() {
    let linked = managed(TestNode::local(Arc::default()).with_store());
    let (second, open) = second_node(&linked);
    create(
        &linked.rig,
        entry(
            NAME,
            PROD,
            VARIABLE,
            PROD_VALUE,
            &[&linked.id, &second.id()],
        ),
    );
    let (first, other) = (leases(&linked), node_leases(&second));
    eventually(NEVER_HELD, || {
        held(&first, NAME).is_some() && held(&other, NAME).is_some()
    });

    tell_management(
        &linked.rig,
        &linked.node,
        &linked.open,
        Management::OptedOut,
    );
    second.lose(open);

    eventually(NEVER_DROPPED, || {
        held(&first, NAME).is_none() && held(&other, NAME).is_none()
    });
}

/// A value the node sets itself wins over the one the hub lends, and the
/// node's list says so.
#[test]
fn the_nodes_own_value_wins() {
    let linked = managed(TestNode::local(Arc::default()).with_store());
    let leases = leases(&linked);
    install_node_side(Arc::clone(&leases));
    create(
        &linked.rig,
        entry(NAME, PROD, VARIABLE, PROD_VALUE, &[&linked.id]),
    );
    eventually(NEVER_HELD, || held(&leases, NAME).is_some());
    let own = setting(NAME, OWN_VALUE);

    assert_eq!(
        shell_value(&ShellEnvConfig::default(), NAME).as_deref(),
        Some(PROD_VALUE)
    );
    assert_eq!(shell_value(&own, NAME).as_deref(), Some(OWN_VALUE));
    let own = SpaceShellEnv::of(&own, &SpaceContext::detached());
    let rows = lent_rows(&own, None, &HubLayer::current());
    assert_eq!(rows[0].entry.label, PROD);
    assert_eq!(rows[0].status, LentStatus::Overridden(OwnSource::Set));
}

/// The hub's own shell commands take the entry it chose for a name in
/// place of its config's value, and none once it chose none.
#[test]
fn the_hub_uses_its_choice_or_skips_the_name() {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(HUB_USES_TEST, &[]);
        return;
    }
    configure_hub();
    let rig = Rig::start();
    let hub_config = setting(NAME, CONFIG_VALUE);
    let configured = format!("{CONFIG_ENTRY_PREFIX}{NAME}");
    assert_eq!(listed(&read_env(&rig), &configured)["used_on_hub"], true);

    let (_, prod) = create(
        &rig,
        json!({ "name": NAME, "label": PROD, "kind": VARIABLE, "value": PROD_VALUE, "use_on_hub": true }),
    );

    assert_eq!(shell_value(&hub_config, NAME).as_deref(), Some(PROD_VALUE));
    let page = read_env(&rig);
    assert_eq!(listed(&page, &prod)["used_on_hub"], true);
    assert_eq!(listed(&page, &configured)["used_on_hub"], false);

    let skipped = write(
        &rig,
        Method::PUT,
        &format!("{HUB_USES_PATH}{NAME}"),
        json!({ "entry": null }),
    );

    assert_eq!(skipped.status, StatusCode::OK, "{}", skipped.body);
    assert_eq!(shell_value(&hub_config, NAME), None);
    let skipped_page = body(&read_env(&rig));
    assert_eq!(skipped_page["names"][0]["skipped_on_hub"], true);

    let restored = write(
        &rig,
        Method::PUT,
        &format!("{HUB_USES_PATH}{NAME}"),
        json!({ "entry": configured }),
    );

    assert_eq!(restored.status, StatusCode::OK, "{}", restored.body);
    assert_eq!(
        shell_value(&hub_config, NAME).as_deref(),
        Some(CONFIG_VALUE)
    );

    let chosen = write(
        &rig,
        Method::PUT,
        &format!("{HUB_USES_PATH}{NAME}"),
        json!({ "entry": prod }),
    );
    assert_eq!(chosen.status, StatusCode::OK, "{}", chosen.body);
    let deleted = write(&rig, Method::DELETE, &entry_path(&prod), Value::Null);

    assert_eq!(deleted.status, StatusCode::OK, "{}", deleted.body);
    assert_eq!(
        shell_value(&hub_config, NAME).as_deref(),
        Some(CONFIG_VALUE)
    );
    let page = read_env(&rig);
    assert_eq!(listed(&page, &configured)["used_on_hub"], true);
    assert_eq!(body(&page)["names"][0]["skipped_on_hub"], false);
    println!("{OWN_CONFIG_DONE}");
}

/// Unsetting the hub's config value of a name takes its entry off every
/// node, so a value set under the name later reaches none of them unasked.
#[test]
fn a_config_value_unset_on_the_hub_is_taken_off_its_holders() {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(UNSET_TEST, &[]);
        return;
    }
    let config_path = configure_hub();
    let rig = Rig::around(TestServer::start_with_access(Access {
        config_path: Some(config_path),
        ..Access::default()
    }));
    let linked = Linked::around(rig, TestNode::local(Arc::default()));
    manage(&linked.rig, &linked.node, &linked.open);
    let configured = format!("{CONFIG_ENTRY_PREFIX}{NAME}");
    let given = change_now(
        &linked.rig,
        json!([{ "resource": variable(&configured), "add": nodes(&[&linked.id]) }]),
    );
    assert_eq!(
        holding(&given, &linked.id)["variables"],
        json!([configured])
    );

    let own_env = linked.rig.send(Method::GET, &self_path(ENV_PATH), None);
    let unset = linked
        .rig
        .hub
        .send(Method::PATCH, &self_path(ENV_PATH), |request| {
            request
                .bearer_auth(&linked.rig.token)
                .header(IF_MATCH, etag(&own_env))
                .json(&json!({ "ops": [{ "op": "unset", "name": NAME }] }))
        });

    assert_eq!(unset.status, StatusCode::OK, "{}", unset.body);
    assert_eq!(
        holding(&assignments(&linked.rig), &linked.id)["variables"],
        json!([])
    );
    println!("{OWN_CONFIG_DONE}");
}

/// A switch whose new entry the node refused leaves the node the entry it
/// held, and says why the removal was refused.
#[test]
fn a_switch_whose_new_entry_is_refused_leaves_the_old_one() {
    let linked = managed(TestNode::local(Arc::default()).with_store());
    let (_, staging) = create(
        &linked.rig,
        entry(NAME, STAGING, VARIABLE, STAGING_VALUE, &[]),
    );
    let (_, prod) = create(
        &linked.rig,
        entry(NAME, PROD, VARIABLE, PROD_VALUE, &[&linked.id]),
    );
    let leases = leases(&linked);
    eventually(NEVER_HELD, || held(&leases, NAME).is_some());
    links(&linked).hub_provider_accounts.note_refused(
        &linked.id,
        Refusals {
            variables: vec![RefusedVariable {
                id: staging.clone(),
                code: REFUSED_VARIABLE_NAME.to_owned(),
            }],
            ..Refusals::default()
        },
    );

    let switched = change_now(
        &linked.rig,
        json!([
            { "resource": variable(&staging), "add": nodes(&[&linked.id]) },
            { "resource": variable(&prod), "remove": nodes(&[&linked.id]) },
        ]),
    );

    assert_eq!(
        outcomes(&switched),
        [
            outcome(&linked.id, REFUSED, Some(NODE_REFUSED_KIND)),
            outcome(&linked.id, REFUSED, Some(SWITCH_REFUSED_KIND)),
        ]
    );
    assert_eq!(body(&switched)["results"][1]["reason"], NODE_REFUSED_KIND);
    assert_eq!(holding(&switched, &linked.id)["variables"], json!([prod]));
}

/// Keeping a secret for a node that holds a variable of its name switches
/// the node to a new secret entry, and leaves the variable as it was.
#[test]
fn keeping_a_secret_for_a_variable_switches_the_node_to_a_new_secret() {
    let linked = managed(TestNode::local(Arc::default()).with_store());
    let (_, prod) = create(
        &linked.rig,
        entry(NAME, PROD, VARIABLE, PROD_VALUE, &[&linked.id]),
    );
    let leases = leases(&linked);
    eventually(NEVER_HELD, || {
        held(&leases, NAME).as_deref() == Some(PROD_VALUE)
    });

    let kept = keep(
        &linked.rig,
        json!({ "node": linked.id, "name": NAME, "value": SECRET, "label": STAGING, "replace": { "id": prod, "holders": [linked.id] } }),
    );

    assert_eq!(kept.status, StatusCode::OK, "{}", kept.body);
    let reply = body(&kept);
    let secret = reply["entry"]["id"].as_str().unwrap().to_owned();
    assert_ne!(secret, prod);
    assert_eq!(reply["entry"]["kind"], SECRET_KIND);
    assert_eq!(
        reply["lent"]
            .as_array()
            .unwrap()
            .iter()
            .map(|lent| lent["outcome"].clone())
            .collect::<Vec<_>>(),
        [ASSIGNED, REMOVED]
    );
    let digest = reply["digest"].as_str().unwrap().to_owned();
    eventually(NEVER_HELD, || {
        held(&leases, NAME).as_deref() == Some(SECRET)
            && held_digest(&leases, NAME).as_deref() == Some(digest.as_str())
    });
    let page = read_env(&linked.rig);
    assert_eq!(listed(&page, &prod)["holders"], json!([]));
    let revealed = linked
        .rig
        .send(Method::POST, REVEAL_PATH, Some(json!({ "id": prod })));
    assert_eq!(body(&revealed)["value"], PROD_VALUE);
    let store = fs::read(serve_directory(&linked.rig).join(STORE_FILE)).unwrap();
    assert!(!contains(&store, SECRET));
}

/// Keeping a secret the node holds replaces its value for every holder
/// the keep confirmed, under the same entry.
#[test]
fn keeping_a_secret_the_node_holds_replaces_its_value() {
    let linked = managed(TestNode::local(Arc::default()).with_store());
    let (_, secret) = create(
        &linked.rig,
        entry(NAME, PROD, SECRET_KIND, SECRET, &[&linked.id]),
    );
    let leases = leases(&linked);
    eventually(NEVER_HELD, || {
        held(&leases, NAME).as_deref() == Some(SECRET)
    });

    let kept = keep(
        &linked.rig,
        json!({ "node": linked.id, "name": NAME, "value": REPLACED_SECRET, "replace": { "id": secret, "holders": [linked.id] } }),
    );

    assert_eq!(kept.status, StatusCode::OK, "{}", kept.body);
    let reply = body(&kept);
    assert_eq!(reply["entry"]["id"], secret);
    assert_eq!(reply.get("lent"), None);
    let digest = reply["digest"].as_str().unwrap().to_owned();
    eventually(NEVER_HELD, || {
        held(&leases, NAME).as_deref() == Some(REPLACED_SECRET)
            && held_digest(&leases, NAME).as_deref() == Some(digest.as_str())
    });
}

/// A change that takes a variable for a secret is refused, so a value
/// meant as a secret never lands in a variable anyone may reveal.
#[test]
fn a_change_that_takes_a_variable_for_a_secret_is_refused() {
    let rig = Rig::start();
    let (_, prod) = create(&rig, entry(NAME, PROD, VARIABLE, PROD_VALUE, &[]));

    let changed = write(
        &rig,
        Method::PATCH,
        &entry_path(&prod),
        json!({ "value": SECRET, "kind": SECRET_KIND }),
    );

    assert_eq!(changed.status, StatusCode::CONFLICT, "{}", changed.body);
    assert_eq!(body(&changed)[KIND_FIELD], KIND_MISMATCH_KIND);
    let revealed = rig.send(Method::POST, REVEAL_PATH, Some(json!({ "id": prod })));
    assert_eq!(body(&revealed)["value"], PROD_VALUE);
}

#[derive(Debug)]
enum Confirmed {
    /// A holder the entry no longer has.
    OtherHolders,
    /// No entry, while the node holds one.
    Nothing,
}

/// A keep that names other holders, or no entry while the node holds one,
/// keeps nothing and answers the node's entry and its holders now.
#[test_case(Confirmed::OtherHolders ; "other_holders")]
#[test_case(Confirmed::Nothing ; "nothing")]
fn a_keep_whose_holders_changed_keeps_nothing(confirmed: Confirmed) {
    let linked = managed(TestNode::local(Arc::default()));
    let (_, secret) = create(
        &linked.rig,
        entry(NAME, PROD, SECRET_KIND, SECRET, &[&linked.id]),
    );
    let replace = match confirmed {
        Confirmed::OtherHolders => {
            json!({ "id": secret, "holders": [linked.id, ELSEWHERE] })
        }
        Confirmed::Nothing => Value::Null,
    };
    let before = fs::read(serve_directory(&linked.rig).join(STORE_FILE)).unwrap();

    let kept = keep(
        &linked.rig,
        json!({ "node": linked.id, "name": NAME, "value": REPLACED_SECRET, "label": STAGING, "replace": replace }),
    );

    assert_eq!(kept.status, StatusCode::CONFLICT, "{}", kept.body);
    let reply = body(&kept);
    assert_eq!(reply[KIND_FIELD], HOLDERS_CHANGED_KIND);
    assert_eq!(reply["held"], secret);
    assert_eq!(reply["holders"], json!([linked.id]));
    let after = fs::read(serve_directory(&linked.rig).join(STORE_FILE)).unwrap();
    assert_eq!(before, after);
}

/// A lent secret reaches the node's memory only: never a file of the node,
/// the logs, an answer of the hub, or the hub's list of entries.
#[test]
fn a_lent_secret_reaches_no_file_log_or_answer() {
    let logs = capture_logs();
    let linked = managed(TestNode::local(Arc::default()).with_store());
    let (created, secret) = create(
        &linked.rig,
        entry(NAME, PROD, SECRET_KIND, SECRET, &[&linked.id]),
    );
    let leases = leases(&linked);
    eventually(NEVER_HELD, || {
        held(&leases, NAME).as_deref() == Some(SECRET)
    });
    let revealed = linked
        .rig
        .send(Method::POST, REVEAL_PATH, Some(json!({ "id": secret })));
    let page = read_env(&linked.rig);
    let given = assignments(&linked.rig);
    let serve = serve_directory(&linked.rig);

    assert_eq!(revealed.status, StatusCode::UNPROCESSABLE_ENTITY);
    for (surface, shown) in [
        (LOGS, logs.text()),
        (ANSWER, created.body),
        (ANSWER, revealed.body),
        (ANSWER, page.body),
        (ANSWER, given.body),
    ] {
        assert!(!shown.contains(SECRET), "{SHOWN_SECRET} {surface}: {shown}");
    }
    for file in [STORE_FILE, ASSIGNMENTS_FILE] {
        let stored = fs::read(serve.join(file)).unwrap();
        assert!(!contains(&stored, SECRET), "{SHOWN_SECRET} {file}");
    }
    for (path, read) in file_contents(linked.node.root()) {
        assert!(!contains(&read, SECRET), "{SHOWN_SECRET} {path}");
    }
}

/// A name no shell command may receive is refused when an entry is saved.
#[test_case(RESERVED_NAME, RESERVED_NAME_KIND ; "reserved")]
#[test_case(INVALID_NAME, INVALID_NAME_KIND ; "invalid")]
fn a_refused_name_is_refused_at_save(name: &str, kind: &str) {
    let rig = Rig::start();

    let refused = write(
        &rig,
        Method::POST,
        ENTRIES_PATH,
        entry(name, PROD, VARIABLE, PROD_VALUE, &[]),
    );

    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
    assert_eq!(body(&refused)[KIND_FIELD], kind);
}

/// A node told an entry of a name no shell command may receive shows it
/// refused, asks for no value, and tells the hub. The hub lends an entry
/// first, as a hub that lends nothing forgets what the node refused, and
/// it tells the node its managed tenure only after the node shows managed.
#[test]
fn a_refused_name_is_refused_on_receipt() {
    let linked = managed(TestNode::local(Arc::default()).with_store());
    create(
        &linked.rig,
        entry(NAME, PROD, VARIABLE, PROD_VALUE, &[&linked.id]),
    );
    let leases = leases(&linked);
    eventually(NEVER_HELD, || {
        held(&leases, NAME).as_deref() == Some(PROD_VALUE)
    });
    let tenure = linked
        .node
        .trust
        .managing_hub(now_ms())
        .unwrap()
        .map(|(_, enrollment)| enrollment.tenure().clone());
    let told = HubVariable {
        id: format!("env_{RESERVED_NAME}"),
        name: RESERVED_NAME.to_owned(),
        label: PROD.to_owned(),
        kind: HubVariableKind::Variable,
        digest: "d".repeat(HUB_VARIABLE_DIGEST_CHARS),
    };

    leases.told(
        &hub_id(&linked),
        tenure,
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        vec![told.clone()],
    );

    let lent = leases.lent_variables();
    assert!(lent.held.is_empty());
    assert_eq!(
        lent.withheld[0].reason,
        Withheld::Refused(REFUSED_VARIABLE_NAME.to_owned())
    );
    eventually(NEVER_REFUSED, || {
        holding(&assignments(&linked.rig), &linked.id)["refused_variables"]
            == json!([{ "id": told.id, "code": REFUSED_VARIABLE_NAME }])
    });
}
