//! The hub library: entries kept at the revision of their files, names unique
//! per kind, copied in from a node's own library, and given to nodes and to
//! the hub itself, whose own hub-managed directory takes up each change at
//! once and loads each entry as `hub:<name>`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use caudra_agent::command::hub_commands;
use caudra_agent::prompt::profile::PromptProfileCatalog;
use caudra_agent::tools::native::skill::{SKILL_FILE, SkillScope, SkillTool};
use caudra_config::LinkService;
use caudra_link::control::Message as ControlMessage;
use caudra_link::identity::random_id;
use caudra_link::{Channel, ChannelKind, CloseCode, HubTrust, LinkError, Management, OpenHeader};
use caudra_storage::hub_managed::{SKILLS_DIR, hub_managed_dir, hub_name};
use futures_lite::future;
use futures_lite::io::AsyncWriteExt;
use http::header::{ETAG, IF_MATCH, IF_NONE_MATCH};
use http::{HeaderName, Method, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;
use tokio::{task, time};

use super::headless::{parts, run, state_dir};
use super::hub_assignments::{
    ASSIGNED, REFUSED, assignments, body, change, change_now, holding, nodes, outcome, outcomes,
};
use super::hub_credentials::{etag, managed, tell_management};
use super::relay::{Process, ended, refusal};
use super::{HUB_LABEL, KIND_FIELD, Linked, Rig, TestNode, WAIT, eventually, link_hub, now_ms};
use crate::link::LinkHub;
use crate::link::dial::LinkStore;
use crate::link::headless::pair_hub;
use crate::link::hub_env::NAME_CONFLICT_KIND;
use crate::link::hub_library::{SKILL_COMMAND_CLASH_KIND, UNKNOWN_ENTRY_KIND};
use crate::link::library_sync::{
    LIBRARY_SYNC_VERSION, LibraryFrame, MAX_LIBRARY_FRAME, Wanted, read_frame, write_frame,
};
use crate::manage::library::{LIBRARY_PATH, test_library_roots};
use crate::node::SELF_NODE;
use crate::precondition::{REVISION_REQUIRED_KIND, STALE_KIND};
use crate::test_server::{Reply, private_dir};

const LIBRARY_PATH_ON_HUB: &str = "/api/hub-library";
const ENTRIES_PATH: &str = "/api/hub-library/entries";
const IMPORT_PATH: &str = "/api/hub-library/import";
const ANY_REVISION: &str = "*";
const SKILL: &str = "skill";
const PROFILE: &str = "profile";
const COMMAND: &str = "command";
const SKILLS_SEGMENT: &str = "skills";
const SKILL_NAME: &str = "review";
const OTHER_SKILL_NAME: &str = "audit";
const RENAMED: &str = "inspect";
const PROFILE_NAME: &str = "terse";
const COMMAND_NAME: &str = "deploy";
const SKILL_TEXT: &str = "---\ndescription: Review the diff\n---\nRead the diff, then review it.\n";
const EDITED_SKILL_TEXT: &str = "---\ndescription: Review the diff\n---\nRead the diff twice.\n";
const NODE_SKILL_TEXT: &str =
    "---\ndescription: The node's review\n---\nReview as the node does.\n";
const PROFILE_TEXT: &str = "---\ndescription: Terse\n---\nAnswer in one line.\n";
const PROFILE_BODY: &str = "Answer in one line.";
const COMMAND_TEXT: &str = "---\ndescription: Deploy\n---\nDeploy $ARGUMENTS\n";
const DESCRIPTION: &str = "Review the diff";
const MD: &str = ".md";
const STALE_REVISION: &str = "\"0000\"";
const CURRENT: &str = "current";
const UNKNOWN_NODE: &str = "unknown_node";
const WORK_PROVIDER: &str = "anthropic";
const WORK_CREDENTIAL: &str = "work";
const NOTES_FILE: &str = "notes.md";
const NOTES_TEXT: &str = "Check the tests too.\n";
const OFFLINE: &str = "offline";
const UNKNOWN_ENTRY: &str = "unknown";
const FIRST_SEQ: u64 = 1;
const NEVER_SYNCING: &str = "the node never opened its library channel";
const STILL_SYNCING: &str = "the node's library channel never closed";
const NEVER_REPORTED: &str = "the node never said it holds its entries";
const NEVER_SETTLED: &str = "the node never settled its hub-managed library";
const NEVER_MANAGED: &str = "the hub never heard that it manages the node";
const NEVER_ANSWERED: &str = "the hub never answered";
const NEVER_STOPPED: &str = "the node never stopped";
const NEVER_SET: &str = "the node's pins stayed busy";

fn files(path: &str, text: &str) -> Value {
    json!([{ "path": path, "content": text }])
}

fn single(name: &str, text: &str) -> Value {
    files(&format!("{name}{MD}"), text)
}

fn post_entry(rig: &Rig, kind: &str, name: &str, sent: Value, header: Option<&str>) -> Reply {
    rig.hub.send(Method::POST, ENTRIES_PATH, |request| {
        let request = request
            .bearer_auth(&rig.token)
            .json(&json!({ "kind": kind, "name": name, "files": sent }));
        match header {
            Some(header) => request.header(IF_NONE_MATCH, header),
            None => request,
        }
    })
}

/// Adds an entry and answers its id and revision.
fn create(rig: &Rig, kind: &str, name: &str, sent: Value) -> (String, String) {
    let reply = post_entry(rig, kind, name, sent, Some(ANY_REVISION));
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
    (
        body(&reply)["id"].as_str().unwrap().to_owned(),
        reply.headers[ETAG].to_str().unwrap().to_owned(),
    )
}

fn entry_path(id: &str) -> String {
    format!("{ENTRIES_PATH}/{id}")
}

fn at(
    rig: &Rig,
    method: Method,
    path: &str,
    header: (HeaderName, &str),
    sent: Option<Value>,
) -> Reply {
    rig.hub.send(method, path, |request| {
        let request = request.bearer_auth(&rig.token).header(header.0, header.1);
        match &sent {
            Some(sent) => request.json(sent),
            None => request,
        }
    })
}

fn replace(rig: &Rig, id: &str, revision: &str, sent: Value) -> Reply {
    at(
        rig,
        Method::PUT,
        &entry_path(id),
        (IF_MATCH, revision),
        Some(sent),
    )
}

fn delete(rig: &Rig, id: &str, revision: &str) -> Reply {
    at(
        rig,
        Method::DELETE,
        &entry_path(id),
        (IF_MATCH, revision),
        None,
    )
}

fn kind_of(reply: &Reply) -> Value {
    body(reply)[KIND_FIELD].clone()
}

fn library_entry(kind: &str, id: &str) -> Value {
    json!({ "kind": kind, "id": id })
}

/// The hub's own hub-managed root.
fn own_root(rig: &Rig) -> PathBuf {
    hub_managed_dir(rig.hub.state_dir.persistent_path())
}

/// The hub's own `hub:` skills, as a session of its reads them.
fn hub_skills(rig: &Rig) -> Vec<(String, String)> {
    skills_in(rig.hub.state_dir.persistent_path())
}

/// The `hub:` skills a session of the state at `state` reads.
fn skills_in(state: &Path) -> Vec<(String, String)> {
    let project = TempDir::new().unwrap();
    let roots = test_library_roots(state);
    SkillTool::in_project_within(project.path(), roots)
        .inventory()
        .into_iter()
        .filter(|skill| skill.scope == SkillScope::Hub)
        .map(|skill| (skill.name, skill.description))
        .collect()
}

fn own_skill_file(root: &Path, name: &str) -> PathBuf {
    root.join(SKILLS_DIR).join(name).join(SKILL_FILE)
}

/// Gives `entry` to the hub itself, at the assignments' revision now.
fn give_self(rig: &Rig, entry: Value) -> Reply {
    change_now(
        rig,
        json!([{ "resource": entry, "add": nodes(&[SELF_NODE]) }]),
    )
}

fn take_self(rig: &Rig, entry: Value) -> Reply {
    change_now(
        rig,
        json!([{ "resource": entry, "remove": nodes(&[SELF_NODE]) }]),
    )
}

#[test]
fn an_entry_is_written_at_the_revision_it_was_read() {
    let rig = Rig::start();
    let without_precondition =
        post_entry(&rig, SKILL, SKILL_NAME, files(SKILL_FILE, SKILL_TEXT), None);
    assert_eq!(
        without_precondition.status,
        StatusCode::PRECONDITION_REQUIRED,
        "{}",
        without_precondition.body
    );
    assert_eq!(kind_of(&without_precondition), REVISION_REQUIRED_KIND);

    let (id, revision) = create(&rig, SKILL, SKILL_NAME, files(SKILL_FILE, SKILL_TEXT));
    let read = rig.send(Method::GET, &entry_path(&id), None);
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    assert_eq!(body(&read)["files"][0]["content"], SKILL_TEXT);
    assert_eq!(body(&read)["description"], DESCRIPTION);

    let stale = replace(
        &rig,
        &id,
        STALE_REVISION,
        json!({ "files": files(SKILL_FILE, EDITED_SKILL_TEXT) }),
    );
    assert_eq!(
        stale.status,
        StatusCode::PRECONDITION_FAILED,
        "{}",
        stale.body
    );
    assert_eq!(kind_of(&stale), STALE_KIND);

    let replaced = replace(
        &rig,
        &id,
        &revision,
        json!({ "files": files(SKILL_FILE, EDITED_SKILL_TEXT), "rename": RENAMED }),
    );
    assert_eq!(replaced.status, StatusCode::OK, "{}", replaced.body);
    assert_eq!(body(&replaced)["name"], RENAMED);
    let edited = replaced.headers[ETAG].to_str().unwrap().to_owned();
    assert_ne!(edited, revision);

    assert_eq!(
        delete(&rig, &id, &revision).status,
        StatusCode::PRECONDITION_FAILED
    );
    let deleted = delete(&rig, &id, &edited);
    assert_eq!(deleted.status, StatusCode::OK, "{}", deleted.body);
    assert_eq!(body(&deleted)["withdrawn"], json!([]));
    let listed = rig.send(Method::GET, LIBRARY_PATH_ON_HUB, None);
    assert_eq!(body(&listed)["entries"], json!([]));
    assert_eq!(
        rig.send(Method::GET, &entry_path(&id), None).status,
        StatusCode::NOT_FOUND
    );
}

/// One name per kind: a second entry of a name, or a rename onto one, is
/// refused, while a profile may share it. A skill and a command never do.
#[test]
fn a_name_is_taken_once_per_kind() {
    let rig = Rig::start();
    let (first, _) = create(&rig, SKILL, SKILL_NAME, files(SKILL_FILE, SKILL_TEXT));
    let (other, other_revision) =
        create(&rig, SKILL, OTHER_SKILL_NAME, files(SKILL_FILE, SKILL_TEXT));

    let again = post_entry(
        &rig,
        SKILL,
        SKILL_NAME,
        files(SKILL_FILE, SKILL_TEXT),
        Some(ANY_REVISION),
    );
    let renamed_onto = replace(
        &rig,
        &other,
        &other_revision,
        json!({ "files": files(SKILL_FILE, SKILL_TEXT), "rename": SKILL_NAME }),
    );

    for refused in [&again, &renamed_onto] {
        assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
        assert_eq!(kind_of(refused), NAME_CONFLICT_KIND);
        assert_eq!(body(refused)["id"], first);
    }
    create(&rig, PROFILE, SKILL_NAME, single(SKILL_NAME, PROFILE_TEXT));
    let clash = post_entry(
        &rig,
        COMMAND,
        SKILL_NAME,
        single(SKILL_NAME, COMMAND_TEXT),
        Some(ANY_REVISION),
    );
    assert_eq!(clash.status, StatusCode::CONFLICT, "{}", clash.body);
    assert_eq!(kind_of(&clash), SKILL_COMMAND_CLASH_KIND);
}

#[test]
fn an_entry_that_would_not_load_is_refused() {
    let rig = Rig::start();

    let reply = post_entry(
        &rig,
        SKILL,
        SKILL_NAME,
        files(SKILL_NAME, SKILL_TEXT),
        Some(ANY_REVISION),
    );

    assert_eq!(
        reply.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        reply.body
    );
    assert_eq!(
        body(&rig.send(Method::GET, LIBRARY_PATH_ON_HUB, None))["entries"],
        json!([])
    );
}

/// The hub copies a node's own skill through its manage API, under its own
/// name or another, and never over an entry of the same name.
#[test]
fn a_nodes_own_entry_is_imported() {
    let linked = managed(TestNode::local(Arc::default()));
    let own = linked.path(&format!("{LIBRARY_PATH}/{SKILLS_SEGMENT}/{SKILL_NAME}"));
    let written = at(
        &linked.rig,
        Method::PUT,
        &own,
        (IF_NONE_MATCH, ANY_REVISION),
        Some(json!({ "files": files(SKILL_FILE, NODE_SKILL_TEXT) })),
    );
    assert_eq!(written.status, StatusCode::CREATED, "{}", written.body);
    let import = |rename: Option<&str>| {
        linked.rig.send(
            Method::POST,
            IMPORT_PATH,
            Some(json!({ "node": linked.id, "kind": SKILL, "name": SKILL_NAME, "rename": rename })),
        )
    };

    let imported = import(None);
    let again = import(None);
    let renamed = import(Some(RENAMED));

    assert_eq!(imported.status, StatusCode::CREATED, "{}", imported.body);
    let id = body(&imported)["id"].as_str().unwrap().to_owned();
    let read = linked.rig.send(Method::GET, &entry_path(&id), None);
    assert_eq!(body(&read)["files"][0]["content"], NODE_SKILL_TEXT);
    assert_eq!(again.status, StatusCode::CONFLICT, "{}", again.body);
    assert_eq!(kind_of(&again), NAME_CONFLICT_KIND);
    assert_eq!(renamed.status, StatusCode::CREATED, "{}", renamed.body);
    assert_eq!(body(&renamed)["name"], RENAMED);
}

#[test]
fn an_import_of_an_entry_the_node_lacks_is_the_nodes_answer() {
    let linked = managed(TestNode::local(Arc::default()));

    let reply = linked.rig.send(
        Method::POST,
        IMPORT_PATH,
        Some(json!({ "node": linked.id, "kind": SKILL, "name": SKILL_NAME })),
    );

    assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.body);
    assert_eq!(
        body(&linked.rig.send(Method::GET, LIBRARY_PATH_ON_HUB, None))["entries"],
        json!([])
    );
}

/// Given to the hub itself, every kind lands in its own hub-managed
/// directory and loads as `hub:<name>`; an edit follows, and taking it off
/// or deleting it takes the copy away.
#[test]
fn the_hub_holds_what_it_gives_itself() {
    let rig = Rig::start();
    let root = own_root(&rig);
    let (skill, skill_revision) = create(&rig, SKILL, SKILL_NAME, files(SKILL_FILE, SKILL_TEXT));
    let (profile, _) = create(
        &rig,
        PROFILE,
        PROFILE_NAME,
        single(PROFILE_NAME, PROFILE_TEXT),
    );
    let (command, _) = create(
        &rig,
        COMMAND,
        COMMAND_NAME,
        single(COMMAND_NAME, COMMAND_TEXT),
    );
    let mut changes = rig.hub.server.links().unwrap().hub_library.changes();

    let given = change_now(
        &rig,
        json!([
            { "resource": library_entry(SKILL, &skill), "add": nodes(&[SELF_NODE]) },
            { "resource": library_entry(PROFILE, &profile), "add": nodes(&[SELF_NODE]) },
            { "resource": library_entry(COMMAND, &command), "add": nodes(&[SELF_NODE]) },
        ]),
    );

    assert!(changes.has_changed().unwrap());
    changes.mark_unchanged();
    assert_eq!(
        outcomes(&given),
        vec![outcome(SELF_NODE, ASSIGNED, None); 3]
    );
    assert_eq!(body(&given)["hub_library"].as_array().unwrap().len(), 3);
    assert_eq!(
        hub_skills(&rig),
        [(hub_name(SKILL_NAME), DESCRIPTION.to_owned())]
    );
    let profiles = PromptProfileCatalog::discover_with_hub(None, Some(&root), false);
    assert_eq!(
        profiles
            .resolve(Some(&hub_name(PROFILE_NAME)))
            .unwrap()
            .unwrap()
            .body()
            .trim(),
        PROFILE_BODY
    );
    let commands = hub_commands(&root);
    assert_eq!(
        commands
            .iter()
            .map(|command| command.display_name())
            .collect::<Vec<_>>(),
        [format!("/{}", hub_name(COMMAND_NAME))]
    );
    let listed = rig.send(Method::GET, LIBRARY_PATH_ON_HUB, None);
    let held = body(&listed)["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == skill)
        .unwrap()
        .clone();
    assert_eq!(
        held["holders"],
        json!([{ "holder": SELF_NODE, "status": CURRENT }])
    );

    let edited = replace(
        &rig,
        &skill,
        &skill_revision,
        json!({ "files": files(SKILL_FILE, EDITED_SKILL_TEXT) }),
    );
    assert_eq!(edited.status, StatusCode::OK, "{}", edited.body);
    assert!(changes.has_changed().unwrap());
    assert_eq!(
        fs::read_to_string(own_skill_file(&root, SKILL_NAME)).unwrap(),
        EDITED_SKILL_TEXT
    );

    take_self(&rig, library_entry(SKILL, &skill));
    assert!(!own_skill_file(&root, SKILL_NAME).exists());
    assert!(hub_skills(&rig).is_empty());

    let revision = rig.send(Method::GET, &entry_path(&command), None).headers[ETAG]
        .to_str()
        .unwrap()
        .to_owned();
    let deleted = delete(&rig, &command, &revision);
    assert_eq!(body(&deleted)["withdrawn"], json!([SELF_NODE]));
    assert!(hub_commands(&root).is_empty());
    assert_eq!(body(&assignments(&rig))["hub_library"], json!([profile]));
}

/// A node that keeps its own entry of the name gets the hub's all the same,
/// and the answer warns of it, as it does for the hub itself.
#[test]
fn a_holder_with_an_own_entry_of_the_name_is_warned_of() {
    let linked = managed(TestNode::local(Arc::default()));
    let rig = &linked.rig;
    let own = linked.path(&format!("{LIBRARY_PATH}/{SKILLS_SEGMENT}/{SKILL_NAME}"));
    at(
        rig,
        Method::PUT,
        &own,
        (IF_NONE_MATCH, ANY_REVISION),
        Some(json!({ "files": files(SKILL_FILE, NODE_SKILL_TEXT) })),
    );
    let hub_own = test_library_roots(rig.hub.state_dir.persistent_path())
        .config
        .unwrap()
        .join(SKILLS_SEGMENT)
        .join(SKILL_NAME);
    fs::create_dir_all(&hub_own).unwrap();
    fs::write(hub_own.join(SKILL_FILE), SKILL_TEXT).unwrap();
    let (skill, _) = create(rig, SKILL, SKILL_NAME, files(SKILL_FILE, SKILL_TEXT));
    let (other, _) = create(rig, SKILL, OTHER_SKILL_NAME, files(SKILL_FILE, SKILL_TEXT));

    let given = change_now(
        rig,
        json!([
            { "resource": library_entry(SKILL, &skill), "add": nodes(&[linked.id.as_str(), SELF_NODE]) },
            { "resource": library_entry(SKILL, &other), "add": nodes(&[&linked.id]) },
        ]),
    );

    assert_eq!(
        body(&given)["same_name_on_node"],
        json!([{ "id": skill, "kind": SKILL, "name": SKILL_NAME, "nodes": [linked.id, SELF_NODE] }])
    );
    let holding = holding(&given, &linked.id);
    assert_eq!(holding["library"].as_array().unwrap().len(), 2);
    assert_eq!(
        hub_skills(rig),
        [(hub_name(SKILL_NAME), DESCRIPTION.to_owned())]
    );
}

#[test]
fn only_a_library_entry_of_its_kind_is_given() {
    let linked: Linked = managed(TestNode::local(Arc::default()));
    let rig = &linked.rig;
    let (skill, _) = create(rig, SKILL, SKILL_NAME, files(SKILL_FILE, SKILL_TEXT));
    let credential =
        json!({ "kind": "credential", "provider": WORK_PROVIDER, "credential": WORK_CREDENTIAL });

    let given = change(
        rig,
        Some(&etag(&assignments(rig))),
        json!([
            { "resource": library_entry(PROFILE, &skill), "add": nodes(&[&linked.id]) },
            { "resource": credential, "add": nodes(&[SELF_NODE]) },
        ]),
    );

    assert_eq!(given.status, StatusCode::OK, "{}", given.body);
    assert_eq!(
        outcomes(&given),
        [
            outcome(&linked.id, REFUSED, Some(UNKNOWN_ENTRY_KIND)),
            outcome(SELF_NODE, REFUSED, Some(UNKNOWN_NODE)),
        ]
    );
    give_self(rig, library_entry(SKILL, &skill));
}

/// A node the hub manages and that syncs its library over its link.
fn syncing() -> Linked {
    let linked = managed(TestNode::local(Arc::default()).with_store());
    until_syncing(&linked.rig, &linked.id, true);
    linked
}

fn links(rig: &Rig) -> Arc<LinkHub> {
    Arc::clone(rig.hub.server.links().unwrap())
}

/// Waits, woken each time a library channel opens or ends or a node
/// reports, until `done` holds of the hub.
fn until_reported(rig: &Rig, what: &str, mut done: impl FnMut(&LinkHub) -> bool) {
    let links = links(rig);
    let mut reported = links.library_reported();
    rig.hub.block_on(async {
        time::timeout(WAIT, reported.wait_for(|_| done(&links)))
            .await
            .expect(what)
            .unwrap();
    });
}

fn until_syncing(rig: &Rig, id: &str, syncing: bool) {
    let what = if syncing {
        NEVER_SYNCING
    } else {
        STILL_SYNCING
    };
    until_reported(rig, what, |links| links.syncs_library(id) == syncing);
}

/// Waits until node `id` said it holds `held`, each entry's id with its
/// revision, and nothing else.
fn until_held(rig: &Rig, id: &str, held: &[(&str, &str)]) {
    let held: BTreeMap<String, String> = held
        .iter()
        .map(|(entry, revision)| ((*entry).to_owned(), (*revision).to_owned()))
        .collect();
    until_reported(rig, NEVER_REPORTED, |links| {
        links.library_held(id).as_ref() == Some(&held)
    });
}

/// Waits, woken each time `node` settled which hub's library it keeps,
/// until `done` holds of how many times it did.
fn until_settled(node: &TestNode, mut done: impl FnMut(u64) -> bool) {
    let mut settled = node.store.as_ref().unwrap().library_settled().subscribe();
    node.runtime.block_on(async {
        time::timeout(WAIT, settled.wait_for(|settled| done(*settled)))
            .await
            .expect(NEVER_SETTLED)
            .unwrap();
    });
}

/// Entry `id` as the hub lists it.
fn listed(rig: &Rig, id: &str) -> Value {
    let listed = rig.send(Method::GET, LIBRARY_PATH_ON_HUB, None);
    body(&listed)["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == id)
        .unwrap()
        .clone()
}

fn revision_of(rig: &Rig, id: &str) -> String {
    listed(rig, id)["revision"].as_str().unwrap().to_owned()
}

fn give(rig: &Rig, entry: Value, node: &str) -> Reply {
    change_now(rig, json!([{ "resource": entry, "add": nodes(&[node]) }]))
}

fn take(rig: &Rig, entry: Value, node: &str) -> Reply {
    change_now(
        rig,
        json!([{ "resource": entry, "remove": nodes(&[node]) }]),
    )
}

/// Gives skill `id` to node `node`, and waits until it holds it.
fn given(rig: &Rig, id: &str, node: &str) {
    let given = give(rig, library_entry(SKILL, id), node);
    assert_eq!(outcomes(&given), [outcome(node, ASSIGNED, None)]);
    until_held(rig, node, &[(id, &revision_of(rig, id))]);
}

fn skill_files(skill_text: &str) -> Value {
    json!([
        { "path": SKILL_FILE, "content": skill_text },
        { "path": NOTES_FILE, "content": NOTES_TEXT },
    ])
}

fn node_skill(state: &Path) -> PathBuf {
    own_skill_file(&hub_managed_dir(state), SKILL_NAME)
}

fn sent(rig: &Rig) -> Vec<(String, String)> {
    let mut sent = links(rig).take_sent_library_files();
    sent.sort();
    sent
}

fn holders(rig: &Rig, id: &str) -> Value {
    listed(rig, id)["holders"].clone()
}

/// A managed node takes each entry given it into its hub-managed directory,
/// where it loads as `hub:<name>`, fetching only the files it holds no copy
/// of; taking the entry off the node or deleting it takes the copy away.
#[test]
fn a_managed_node_holds_what_it_is_given_and_each_change() {
    let linked = syncing();
    let (rig, node, id) = (&linked.rig, linked.node.root(), linked.id.as_str());
    let (skill, first) = create(rig, SKILL, SKILL_NAME, skill_files(SKILL_TEXT));

    given(rig, &skill, id);

    assert_eq!(
        skills_in(node),
        [(hub_name(SKILL_NAME), DESCRIPTION.to_owned())]
    );
    assert_eq!(
        holders(rig, &skill),
        json!([{ "holder": id, "status": CURRENT }])
    );
    assert_eq!(
        sent(rig),
        [
            (skill.clone(), SKILL_FILE.to_owned()),
            (skill.clone(), NOTES_FILE.to_owned()),
        ]
    );

    let edited = replace(
        rig,
        &skill,
        &first,
        json!({ "files": skill_files(EDITED_SKILL_TEXT) }),
    );
    assert_eq!(edited.status, StatusCode::OK, "{}", edited.body);
    until_held(rig, id, &[(&skill, &revision_of(rig, &skill))]);
    assert_eq!(
        fs::read_to_string(node_skill(node)).unwrap(),
        EDITED_SKILL_TEXT
    );
    assert_eq!(sent(rig), [(skill.clone(), SKILL_FILE.to_owned())]);

    take(rig, library_entry(SKILL, &skill), id);
    until_held(rig, id, &[]);
    assert!(skills_in(node).is_empty());

    given(rig, &skill, id);
    let deleted = delete(rig, &skill, edited.headers[ETAG].to_str().unwrap());
    assert_eq!(body(&deleted)["withdrawn"], json!([id]));
    until_held(rig, id, &[]);
    assert!(!node_skill(node).exists());
}

/// A node that went offline keeps its copies, which the hub lists as
/// current until an edit the node did not hear, then as offline; once it
/// links again it takes the edit.
#[test]
fn an_offline_node_keeps_its_copies_and_catches_up_once_back() {
    let Linked {
        rig,
        node,
        open,
        id,
    } = syncing();
    let (skill, first) = create(&rig, SKILL, SKILL_NAME, files(SKILL_FILE, SKILL_TEXT));
    given(&rig, &skill, &id);

    node.lose(open);
    until_syncing(&rig, &id, false);

    assert_eq!(
        holders(&rig, &skill),
        json!([{ "holder": id, "status": CURRENT }])
    );
    let edited = replace(
        &rig,
        &skill,
        &first,
        json!({ "files": files(SKILL_FILE, EDITED_SKILL_TEXT) }),
    );
    assert_eq!(edited.status, StatusCode::OK, "{}", edited.body);
    assert_eq!(
        holders(&rig, &skill),
        json!([{ "holder": id, "status": OFFLINE }])
    );
    assert_eq!(
        fs::read_to_string(node_skill(node.root())).unwrap(),
        SKILL_TEXT
    );

    let _open = node.reconnect(&rig.hub).unwrap();

    until_held(&rig, &id, &[(&skill, &revision_of(&rig, &skill))]);
    assert_eq!(
        fs::read_to_string(node_skill(node.root())).unwrap(),
        EDITED_SKILL_TEXT
    );
}

/// A node that no longer lets the hub manage it empties its hub-managed
/// directory and closes its library channel.
#[test]
fn a_node_the_hub_no_longer_manages_empties_its_hub_library() {
    let linked = syncing();
    let (rig, id) = (&linked.rig, linked.id.as_str());
    let (skill, _) = create(rig, SKILL, SKILL_NAME, files(SKILL_FILE, SKILL_TEXT));
    given(rig, &skill, id);

    tell_management(rig, &linked.node, &linked.open, Management::OptedOut);

    until_settled(&linked.node, |_| !node_skill(linked.node.root()).exists());
    assert!(skills_in(linked.node.root()).is_empty());
    until_syncing(rig, id, false);
    assert_eq!(holders(rig, &skill), json!([]));
}

/// Once another hub manages the node, it empties what the first gave it.
#[test]
fn a_hand_over_empties_what_the_old_hub_gave() {
    let linked = syncing();
    let (skill, _) = create(
        &linked.rig,
        SKILL,
        SKILL_NAME,
        files(SKILL_FILE, SKILL_TEXT),
    );
    given(&linked.rig, &skill, &linked.id);
    let other = Rig::start();
    let _other_open = linked.node.pair(&other.invite()).unwrap();
    other.until_online(&linked.id, true);
    let other_hub = links(&other).own_id().to_string();
    let pin = linked
        .node
        .trust
        .list()
        .unwrap()
        .into_iter()
        .find(|pin| pin.identity.node_id().to_string() == other_hub)
        .unwrap();

    eventually(NEVER_SET, || {
        linked
            .node
            .trust
            .set_management(&pin.id, Management::Managing)
            .is_ok()
    });
    linked.node.store.as_ref().unwrap().management_changed();
    until_settled(&linked.node, |_| !node_skill(linked.node.root()).exists());
    until_syncing(&linked.rig, &linked.id, false);
}

/// A node its hub removed or revoked empties its hub-managed directory as
/// its link ends.
#[test_case(true ; "removed")]
#[test_case(false ; "revoked")]
fn a_node_its_hub_ends_empties_its_hub_library(removed: bool) {
    let rig = Rig::start();
    let state = private_dir();
    let store = LinkStore::open(state.path()).unwrap();
    pair_hub(&store, &rig.invite(), Some(HUB_LABEL), true).unwrap();
    let id = store.identity().public().node_id().to_string();
    let services = LinkService::ALL.into();
    let (_stop, _, ended) = run(
        store,
        parts(&state_dir(&state), state.path(), services, false),
    );
    rig.until_online(&id, true);
    until_syncing(&rig, &id, true);
    let (skill, _) = create(&rig, SKILL, SKILL_NAME, files(SKILL_FILE, SKILL_TEXT));
    given(&rig, &skill, &id);
    let copy = node_skill(state.path());
    assert!(copy.exists());

    let status = match removed {
        true => rig.remove(&id),
        false => rig.revoke(&id),
    };

    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(ended.recv_timeout(WAIT).expect(NEVER_STOPPED).is_ok());
    assert!(!copy.exists());
}

/// A node the hub does not manage settles its library and opens no channel.
#[test]
fn a_node_the_hub_does_not_manage_opens_no_library_channel() {
    let linked = Linked::start_with(TestNode::local(Arc::default()).with_store());

    until_settled(&linked.node, |settled| settled > 0);

    assert!(!links(&linked.rig).syncs_library(&linked.id));
}

/// A remote node the hub manages, linked over memory.
async fn managed_process(hub: &Arc<LinkHub>) -> Process {
    let process = Process::link(hub).await;
    let root = process
        .state
        .as_ref()
        .unwrap()
        .path()
        .canonicalize()
        .unwrap();
    let trust = HubTrust::open(&root).unwrap();
    let pin = trust.list().unwrap().pop().unwrap();
    trust.set_management(&pin.id, Management::Managing).unwrap();
    let tenure = trust
        .managing_hub(now_ms())
        .unwrap()
        .map(|(_, enrollment)| enrollment.tenure().clone());
    process
        .link
        .control()
        .send(ControlMessage::Management {
            management: Management::Managing,
            tenure,
        })
        .unwrap();
    task::block_in_place(|| {
        eventually(NEVER_MANAGED, || {
            hub.linked()
                .get(&process.key)
                .is_some_and(|node| node.management == Management::Managing)
        })
    });
    process
}

async fn open_library(process: &Process) -> Result<Channel, LinkError> {
    let header = OpenHeader::new(
        ChannelKind::Library,
        random_id().unwrap().to_string(),
        process.key.clone(),
    );
    time::timeout(WAIT, process.link.open(header))
        .await
        .expect(NEVER_ANSWERED)
}

#[derive(Debug, Clone, Copy)]
enum Opener {
    Unmanaged,
    SharingState,
    Second,
}

#[test_case(Opener::Unmanaged ; "a_node_the_hub_does_not_manage")]
#[test_case(Opener::SharingState ; "a_process_sharing_the_hubs_state")]
#[test_case(Opener::Second ; "a_second_channel_of_the_node")]
#[tokio::test(flavor = "multi_thread")]
async fn a_library_channel_is_refused_unless_one_of_a_remote_node_the_hub_manages(opener: Opener) {
    let state = private_dir();
    let hub = Arc::new(link_hub(&state.path().canonicalize().unwrap()));
    let process = match opener {
        Opener::Unmanaged => Process::link(&hub).await,
        Opener::SharingState => Process::sharing(&hub, &state).await,
        Opener::Second => managed_process(&hub).await,
    };
    let _first = match opener {
        Opener::Second => Some(open_library(&process).await.unwrap()),
        Opener::Unmanaged | Opener::SharingState => None,
    };

    assert_eq!(
        refusal(open_library(&process).await),
        CloseCode::PolicyDenied
    );
}

fn framed(frame: &LibraryFrame) -> Vec<u8> {
    let mut bytes = Vec::new();
    future::block_on(write_frame(&mut bytes, frame)).unwrap();
    bytes
}

fn too_large() -> Vec<u8> {
    u32::try_from(MAX_LIBRARY_FRAME + 1)
        .unwrap()
        .to_be_bytes()
        .to_vec()
}

fn want(entry: &str, path: &str) -> LibraryFrame {
    LibraryFrame::Want {
        seq: FIRST_SEQ,
        files: vec![Wanted {
            entry: entry.to_owned(),
            path: path.to_owned(),
        }],
    }
}

#[test_case(false, framed(&want(UNKNOWN_ENTRY, SKILL_FILE)) ; "a_frame_before_the_hello")]
#[test_case(false, framed(&LibraryFrame::Hello { v: LIBRARY_SYNC_VERSION + 1 }) ; "a_hello_of_another_version")]
#[test_case(true, framed(&LibraryFrame::Applied { seq: FIRST_SEQ + 1 }) ; "a_report_of_a_manifest_never_sent")]
#[test_case(true, framed(&LibraryFrame::Sent { seq: FIRST_SEQ }) ; "a_frame_only_the_hub_sends")]
#[test_case(true, framed(&want(UNKNOWN_ENTRY, SKILL_FILE)) ; "a_want_of_a_file_the_manifest_never_named")]
#[test_case(true, too_large() ; "a_frame_too_large")]
#[tokio::test(flavor = "multi_thread")]
async fn a_library_frame_out_of_turn_or_too_large_closes_the_channel(greet: bool, said: Vec<u8>) {
    let state = private_dir();
    let hub = Arc::new(link_hub(&state.path().canonicalize().unwrap()));
    let process = managed_process(&hub).await;
    let mut channel = open_library(&process).await.unwrap();
    if greet {
        let hello = LibraryFrame::Hello {
            v: LIBRARY_SYNC_VERSION,
        };
        write_frame(&mut channel, &hello).await.unwrap();
        let manifest = time::timeout(WAIT, read_frame(&mut channel))
            .await
            .expect(NEVER_ANSWERED)
            .unwrap();
        assert!(
            matches!(
                manifest,
                Some(LibraryFrame::Manifest { seq: FIRST_SEQ, last: true, ref entries, .. })
                    if entries.is_empty()
            ),
            "{manifest:?}"
        );
    }

    channel.write_all(&said).await.unwrap();

    assert_eq!(ended(&mut channel).await, Some(CloseCode::ProtocolError));
}
