//! The hub library: entries kept at the revision of their files, names unique
//! per kind, copied in from a node's own library, and given to nodes and to
//! the hub itself, whose own hub-managed directory takes up each change at
//! once and loads each entry as `hub:<name>`.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Write};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use caudra_agent::command::hub_commands;
use caudra_agent::library::{LibraryRoots, notify_library_changed};
use caudra_agent::prompt::profile::PromptProfileCatalog;
use caudra_agent::tools::native::skill::{SKILL_FILE, SkillScope, SkillTool};
use caudra_config::LinkService;
use caudra_link::control::Message as ControlMessage;
use caudra_link::identity::random_id;
use caudra_link::{Channel, ChannelKind, CloseCode, HubTrust, LinkError, Management, OpenHeader};
use caudra_storage::hub_managed::{SKILLS_DIR, hub_managed_dir, hub_name};
use caudra_storage::id::LibraryEntryId;
use futures_lite::future;
use futures_lite::io::AsyncWriteExt;
use http::header::{CONTENT_TYPE, ETAG, IF_MATCH, IF_NONE_MATCH};
use http::{HeaderName, Method, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;
use tokio::{task, time};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

use super::headless::{parts, run, state_dir};
use super::hub_assignments::{
    ASSIGNED, REFUSED, REMOVED, assignments, body, change, change_now, holding, nodes, outcome,
    outcomes,
};
use super::hub_provider_accounts::{etag, manage, managed, tell_management};
use super::relay::{Process, ended, refusal};
use super::{HUB_LABEL, KIND_FIELD, Linked, Rig, TestNode, WAIT, eventually, link_hub, now_ms};
use crate::link::LinkHub;
use crate::link::dial::LinkStore;
use crate::link::headless::pair_hub;
use crate::link::hub_env::{NAME_CONFLICT_KIND, TOO_MANY_KIND};
use crate::link::hub_library::{SKILL_COMMAND_CLASH_KIND, UNKNOWN_ENTRY_KIND};
use crate::link::library_store::{INVALID_PROBLEM, LibraryStoreError, MAX_ENTRIES};
use crate::link::library_sync::{
    LIBRARY_SYNC_VERSION, LibraryFrame, MAX_LIBRARY_FRAME, Wanted, read_frame, write_frame,
};
use crate::manage::library::store::{Kind, OwnId};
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
const WORK_PROVIDER_ACCOUNT: &str = "work";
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
const ASSIGNED_VIA: &str = "assigned";
const ALL_NODES_VIA: &str = "all_nodes";
const OWN_SOURCE: &str = "own";
const LIBRARY_SOURCE: &str = "library";
const WITHHELD: &str = "withheld";
const ALL_NODES_FIELD: &str = "all_nodes";
const LIBRARY_REVISION_FIELD: &str = "library_revision";
const ALL_NODES_SEGMENT: &str = "/all-nodes";
const NAME_CLASH: &str = "name_clash";
const OWN_ENTRY: &str = "own_entry";
const BULK_PATH: &str = "/api/hub-library/bulk";
const UNPACK_PATH: &str = "/api/library/unpack";
const ZIP_MEDIA_TYPE: &str = "application/zip";
const BARE_STALE_REVISION: &str = "0000";
const INVALID_BODY_KIND: &str = "invalid_body";
const INVALID_ARCHIVE_KIND: &str = "invalid_archive";
const CERTAIN: &str = "certain";
const PROFILES_DIR: &str = "system-prompts";
const TEXT_EXTENSION: &str = ".txt";
const CLIMBING_PATH: &str = "../escape.md";
const EDITED_COMMAND_TEXT: &str = "---\ndescription: Deploy\n---\nDeploy $ARGUMENTS twice\n";
const NAMED_NODE_SKILL_TEXT: &str =
    "---\nname: review\ndescription: The node's review\n---\nReview as the node does.\n";
const RENAMED_NODE_SKILL_TEXT: &str =
    "---\nname: audit\ndescription: The node's review\n---\nReview as the node does.\n";
/// A file name no skill's layout takes.
const UNLAID_FILE: &str = "a\u{7f}b.md";
/// Where a copy of an own skill is made before it takes the skill's place.
const STAGED_EXTENSION: &str = "staged";
#[cfg(unix)]
const UNREADABLE_MODE: u32 = 0o000;
#[cfg(unix)]
const READABLE_MODE: u32 = 0o755;

fn files(path: &str, text: &str) -> Value {
    json!([{ "path": path, "content": text }])
}

fn single(name: &str, text: &str) -> Value {
    files(&format!("{name}{MD}"), text)
}

fn post_body(rig: &Rig, sent: &Value, header: Option<&str>) -> Reply {
    rig.hub.send(Method::POST, ENTRIES_PATH, |request| {
        let request = request.bearer_auth(&rig.token).json(sent);
        match header {
            Some(header) => request.header(IF_NONE_MATCH, header),
            None => request,
        }
    })
}

/// Posts an entry that goes to no node until it is given one.
fn post_entry(rig: &Rig, kind: &str, name: &str, sent: Value, header: Option<&str>) -> Reply {
    post_body(
        rig,
        &json!({ "kind": kind, "name": name, "files": sent, "all_nodes": false }),
        header,
    )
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
    assert_eq!(body(&imported)[ALL_NODES_FIELD], false);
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
        json!([{ "holder": SELF_NODE, "status": CURRENT, "via": ASSIGNED_VIA }])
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
    let (skill, _) = create(rig, SKILL, SKILL_NAME, files(SKILL_FILE, SKILL_TEXT));
    let (other, _) = create(rig, SKILL, OTHER_SKILL_NAME, files(SKILL_FILE, SKILL_TEXT));
    write_own(rig, Kind::Skill, SKILL_NAME, SKILL_TEXT);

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
    let provider_account = json!({ "kind": "provider_account", "provider": WORK_PROVIDER, "provider_account": WORK_PROVIDER_ACCOUNT });

    let given = change(
        rig,
        Some(&etag(&assignments(rig))),
        json!([
            { "resource": library_entry(PROFILE, &skill), "add": nodes(&[&linked.id]) },
            { "resource": provider_account, "add": nodes(&[SELF_NODE]) },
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
        .unwrap_or_else(|| panic!("{id} is not listed in {}", listed.body))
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
        json!([{ "holder": id, "status": CURRENT, "via": ASSIGNED_VIA }])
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
        json!([{ "holder": id, "status": CURRENT, "via": ASSIGNED_VIA }])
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
        json!([{ "holder": id, "status": OFFLINE, "via": ASSIGNED_VIA }])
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

fn own_roots(rig: &Rig) -> LibraryRoots {
    test_library_roots(rig.hub.state_dir.persistent_path())
}

/// The file of the hub's own entry `name` of `kind`, in the directory its
/// sessions read.
fn own_file(rig: &Rig, kind: Kind, name: &str) -> PathBuf {
    let roots = own_roots(rig);
    let single = format!("{name}{MD}");
    match kind {
        Kind::Skill => roots.skill_dirs()[0].join(name).join(SKILL_FILE),
        Kind::Profile => roots.profile_dir().unwrap().join(single),
        Kind::Command => roots.command_dirs()[0].join(single),
    }
}

/// Writes the hub's own entry `name` of `kind` as `text`, as an editor
/// would, and answers its id.
fn write_own(rig: &Rig, kind: Kind, name: &str, text: &str) -> String {
    let file = own_file(rig, kind, name);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, text).unwrap();
    own_id(kind, name)
}

/// The library's revision, as `If-Match` names it.
fn library_etag(rig: &Rig) -> String {
    rig.send(Method::GET, LIBRARY_PATH_ON_HUB, None).headers[ETAG]
        .to_str()
        .unwrap()
        .to_owned()
}

fn switch_all_nodes(rig: &Rig, id: &str, revision: &str, on: bool) -> Reply {
    at(
        rig,
        Method::PUT,
        &format!("{}{ALL_NODES_SEGMENT}", entry_path(id)),
        (IF_MATCH, revision),
        Some(json!({ "on": on })),
    )
}

/// Switches entry `id` to every node or off at the library's revision now.
fn all_nodes(rig: &Rig, id: &str, on: bool) -> Reply {
    let reply = switch_all_nodes(rig, id, &library_etag(rig), on);
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    reply
}

/// Each holder of entry `id` with why it holds it.
fn holders_via(rig: &Rig, id: &str) -> Vec<(String, String)> {
    let mut holders: Vec<(String, String)> = holders(rig, id)
        .as_array()
        .unwrap()
        .iter()
        .map(|holder| {
            (
                holder["holder"].as_str().unwrap().to_owned(),
                holder["via"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    holders.sort();
    holders
}

/// Entry `id`'s revision now, as `If-Match` names it.
fn etag_of(rig: &Rig, id: &str) -> String {
    format!("\"{}\"", revision_of(rig, id))
}

fn entry_etag(reply: &Reply) -> String {
    reply.headers[ETAG].to_str().unwrap().to_owned()
}

/// The hub's own skills, profiles and commands join the library by id,
/// go to no node until given, and read, change and delete through it as
/// their files.
#[test]
fn the_hubs_own_entries_are_listed_and_changed_as_their_files() {
    let rig = Rig::start();
    let skill = write_own(&rig, Kind::Skill, SKILL_NAME, SKILL_TEXT);
    let profile = write_own(&rig, Kind::Profile, PROFILE_NAME, PROFILE_TEXT);
    let command = write_own(&rig, Kind::Command, COMMAND_NAME, COMMAND_TEXT);

    let listed_skill = listed(&rig, &skill);
    assert_eq!(listed_skill["source"], OWN_SOURCE);
    assert_eq!(listed_skill[ALL_NODES_FIELD], false);
    assert_eq!(listed_skill["description"], DESCRIPTION);
    assert_eq!(listed_skill["holders"], json!([]));
    assert!(listed_skill.get("problem").is_none(), "{listed_skill}");
    assert_eq!(listed(&rig, &profile)["kind"], PROFILE);
    assert_eq!(listed(&rig, &command)["kind"], COMMAND);

    let read = rig.send(Method::GET, &entry_path(&skill), None);
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    assert_eq!(body(&read)["files"][0]["content"], SKILL_TEXT);
    let revision = entry_etag(&read);
    let stale = replace(
        &rig,
        &skill,
        STALE_REVISION,
        json!({ "files": files(SKILL_FILE, EDITED_SKILL_TEXT) }),
    );
    assert_eq!(
        stale.status,
        StatusCode::PRECONDITION_FAILED,
        "{}",
        stale.body
    );
    let edited = replace(
        &rig,
        &skill,
        &revision,
        json!({ "files": files(SKILL_FILE, EDITED_SKILL_TEXT) }),
    );
    assert_eq!(edited.status, StatusCode::OK, "{}", edited.body);
    assert_eq!(
        fs::read_to_string(own_file(&rig, Kind::Skill, SKILL_NAME)).unwrap(),
        EDITED_SKILL_TEXT
    );
    assert_ne!(entry_etag(&edited), revision);

    let deleted = delete(&rig, &command, &etag_of(&rig, &command));
    assert_eq!(deleted.status, StatusCode::OK, "{}", deleted.body);
    assert!(!own_file(&rig, Kind::Command, COMMAND_NAME).exists());
    assert_eq!(
        rig.send(Method::GET, &entry_path(&command), None).status,
        StatusCode::NOT_FOUND
    );
}

/// A node given one of the hub's own entries takes each change of its file,
/// however it was made, and gives it up once the file is gone, which also
/// takes it off the node's assignments.
#[test]
fn an_own_entry_follows_its_file_to_the_nodes_that_hold_it() {
    let linked = syncing();
    let (rig, node, id) = (&linked.rig, linked.node.root(), linked.id.as_str());
    let skill = write_own(rig, Kind::Skill, SKILL_NAME, SKILL_TEXT);
    let given = give(rig, library_entry(SKILL, &skill), id);
    assert_eq!(outcomes(&given), [outcome(id, ASSIGNED, None)]);
    until_held(rig, id, &[(&skill, &revision_of(rig, &skill))]);
    assert_eq!(fs::read_to_string(node_skill(node)).unwrap(), SKILL_TEXT);

    fs::write(own_file(rig, Kind::Skill, SKILL_NAME), EDITED_SKILL_TEXT).unwrap();
    notify_library_changed();

    until_held(rig, id, &[(&skill, &revision_of(rig, &skill))]);
    assert_eq!(
        fs::read_to_string(node_skill(node)).unwrap(),
        EDITED_SKILL_TEXT
    );

    fs::remove_dir_all(own_file(rig, Kind::Skill, SKILL_NAME).parent().unwrap()).unwrap();
    notify_library_changed();

    until_held(rig, id, &[]);
    assert!(!node_skill(node).exists());
    assert_eq!(holding(&assignments(rig), id)["library"], json!([]));
}

/// A rename through the library moves the file, and the nodes given the
/// entry and its All managed nodes switch go with it to the new id.
#[test]
fn renaming_an_own_entry_moves_who_holds_it() {
    let linked = syncing();
    let (rig, id) = (&linked.rig, linked.id.as_str());
    let skill = write_own(rig, Kind::Skill, SKILL_NAME, SKILL_TEXT);
    give(rig, library_entry(SKILL, &skill), id);
    all_nodes(rig, &skill, true);

    let renamed = replace(
        rig,
        &skill,
        &etag_of(rig, &skill),
        json!({ "files": files(SKILL_FILE, SKILL_TEXT), "rename": RENAMED }),
    );

    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
    let moved = body(&renamed)["id"].as_str().unwrap().to_owned();
    assert_eq!(moved, own_id(Kind::Skill, RENAMED));
    assert_eq!(body(&renamed)[ALL_NODES_FIELD], true);
    assert!(!own_file(rig, Kind::Skill, SKILL_NAME).exists());
    assert!(own_file(rig, Kind::Skill, RENAMED).exists());
    assert_eq!(holding(&assignments(rig), id)["library"], json!([moved]));
    until_held(rig, id, &[(&moved, &revision_of(rig, &moved))]);
    assert!(own_skill_file(&hub_managed_dir(linked.node.root()), RENAMED).exists());
}

fn own_id(kind: Kind, name: &str) -> String {
    OwnId {
        kind,
        name: name.to_owned(),
    }
    .to_string()
}

fn problem(rig: &Rig, id: &str) -> (String, String) {
    let problem = listed(rig, id)["problem"].clone();
    (
        problem[KIND_FIELD].as_str().unwrap().to_owned(),
        problem["id"].as_str().unwrap().to_owned(),
    )
}

/// An own entry whose name a kept entry of its kind holds, or a skill and
/// a command of the hub's own that share one, is listed with the clash and
/// given to no holder, while the kept entry keeps sending. No entry is
/// added, or renamed, onto a name another holds.
#[test]
fn own_entries_that_clash_are_listed_and_never_given() {
    let linked = managed(TestNode::local(Arc::default()));
    let (rig, node) = (&linked.rig, linked.id.as_str());
    let (kept, _) = create(rig, SKILL, SKILL_NAME, files(SKILL_FILE, SKILL_TEXT));
    let clashing = write_own(rig, Kind::Skill, SKILL_NAME, SKILL_TEXT);
    let own_skill = write_own(rig, Kind::Skill, OTHER_SKILL_NAME, SKILL_TEXT);
    let own_command = write_own(rig, Kind::Command, OTHER_SKILL_NAME, COMMAND_TEXT);

    assert_eq!(
        problem(rig, &clashing),
        (NAME_CLASH.to_owned(), kept.clone())
    );
    assert_eq!(
        problem(rig, &own_skill),
        (SKILL_COMMAND_CLASH_KIND.to_owned(), own_command.clone())
    );
    assert_eq!(
        problem(rig, &own_command),
        (SKILL_COMMAND_CLASH_KIND.to_owned(), own_skill.clone())
    );
    assert!(listed(rig, &kept).get("problem").is_none());

    let given = give(rig, library_entry(SKILL, &clashing), node);
    assert_eq!(outcomes(&given), [outcome(node, REFUSED, Some(NAME_CLASH))]);
    let switched = switch_all_nodes(rig, &own_skill, &library_etag(rig), true);
    assert_eq!(switched.status, StatusCode::CONFLICT, "{}", switched.body);
    assert_eq!(kind_of(&switched), SKILL_COMMAND_CLASH_KIND);

    let onto_own = post_entry(
        rig,
        COMMAND,
        OTHER_SKILL_NAME,
        single(OTHER_SKILL_NAME, COMMAND_TEXT),
        Some(ANY_REVISION),
    );
    assert_eq!(onto_own.status, StatusCode::CONFLICT, "{}", onto_own.body);
    assert_eq!(kind_of(&onto_own), NAME_CONFLICT_KIND);
    assert_eq!(body(&onto_own)["id"], own_command);
    let own_onto_kept = replace(
        rig,
        &own_skill,
        &etag_of(rig, &own_skill),
        json!({ "files": files(SKILL_FILE, SKILL_TEXT), "rename": SKILL_NAME }),
    );
    assert_eq!(
        own_onto_kept.status,
        StatusCode::CONFLICT,
        "{}",
        own_onto_kept.body
    );
    assert_eq!(kind_of(&own_onto_kept), NAME_CONFLICT_KIND);
    assert_eq!(body(&own_onto_kept)["id"], kept);
}

/// The hub uses its own entries already, so it never holds one as a hub
/// entry.
#[test]
fn the_hub_never_holds_its_own_entry() {
    let rig = Rig::start();
    let skill = write_own(&rig, Kind::Skill, SKILL_NAME, SKILL_TEXT);

    let given = give_self(&rig, library_entry(SKILL, &skill));

    assert_eq!(
        outcomes(&given),
        [outcome(SELF_NODE, REFUSED, Some(OWN_ENTRY))]
    );
}

/// An entry added to the library goes to every node the hub manages, one
/// managed later too, never to a node it does not manage. Switched off, it
/// stays only with the nodes given it.
#[test]
fn an_entry_for_all_nodes_reaches_every_managed_node() {
    let linked = syncing();
    let (rig, first) = (&linked.rig, linked.id.as_str());
    let later = TestNode::local(Arc::default()).with_store();
    let later_open = later.pair(&rig.invite()).unwrap();
    let second = later.id();
    rig.until_online(&second, true);
    let created = post_body(
        rig,
        &json!({ "kind": SKILL, "name": SKILL_NAME, "files": files(SKILL_FILE, SKILL_TEXT), "all_nodes": true }),
        Some(ANY_REVISION),
    );
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(body(&created)[ALL_NODES_FIELD], true);
    assert_eq!(body(&created)["source"], LIBRARY_SOURCE);
    let skill = body(&created)["id"].as_str().unwrap().to_owned();
    let revision = revision_of(rig, &skill);

    until_held(rig, first, &[(&skill, &revision)]);
    until_settled(&later, |settled| settled > 0);
    assert!(!node_skill(later.root()).exists());
    assert_eq!(
        holders_via(rig, &skill),
        [(first.to_owned(), ALL_NODES_VIA.to_owned())]
    );

    manage(rig, &later, &later_open);
    until_held(rig, &second, &[(&skill, &revision)]);
    assert!(node_skill(later.root()).exists());
    give(rig, library_entry(SKILL, &skill), first);
    let mut expected = vec![
        (first.to_owned(), ASSIGNED_VIA.to_owned()),
        (second.clone(), ALL_NODES_VIA.to_owned()),
    ];
    expected.sort();
    assert_eq!(holders_via(rig, &skill), expected);

    let stale = switch_all_nodes(rig, &skill, STALE_REVISION, false);
    assert_eq!(
        stale.status,
        StatusCode::PRECONDITION_FAILED,
        "{}",
        stale.body
    );
    let off = all_nodes(rig, &skill, false);
    assert_eq!(body(&off)[ALL_NODES_FIELD], false);
    until_held(rig, &second, &[]);
    assert!(!node_skill(later.root()).exists());
    assert_eq!(
        holders_via(rig, &skill),
        [(first.to_owned(), ASSIGNED_VIA.to_owned())]
    );
    assert!(node_skill(linked.node.root()).exists());
}

/// Taken off a node while it goes to every node, an entry stays with the
/// node through the switch, and an entry with a problem is withheld from
/// every holder.
#[test]
fn a_node_taken_off_an_entry_for_all_nodes_still_holds_it() {
    let linked = managed(TestNode::local(Arc::default()));
    let (rig, node) = (&linked.rig, linked.id.as_str());
    let (skill, _) = create(rig, SKILL, SKILL_NAME, files(SKILL_FILE, SKILL_TEXT));
    give(rig, library_entry(SKILL, &skill), node);
    all_nodes(rig, &skill, true);

    take(rig, library_entry(SKILL, &skill), node);

    assert_eq!(
        holders_via(rig, &skill),
        [(node.to_owned(), ALL_NODES_VIA.to_owned())]
    );
    let own = write_own(rig, Kind::Skill, OTHER_SKILL_NAME, SKILL_TEXT);
    give(rig, library_entry(SKILL, &own), node);
    write_own(rig, Kind::Command, OTHER_SKILL_NAME, COMMAND_TEXT);
    assert_eq!(holders(rig, &own)[0]["status"], WITHHELD);
}

fn node_own_skill(linked: &Linked, text: &str) {
    let own = linked.path(&format!("{LIBRARY_PATH}/{SKILLS_SEGMENT}/{SKILL_NAME}"));
    let written = at(
        &linked.rig,
        Method::PUT,
        &own,
        (IF_NONE_MATCH, ANY_REVISION),
        Some(json!({ "files": files(SKILL_FILE, text) })),
    );
    assert_eq!(written.status, StatusCode::CREATED, "{}", written.body);
}

/// Imported into an entry, a node's own skill replaces its files and keeps
/// its id, name and holders, at the revision the entry was read at.
#[test]
fn an_import_into_an_entry_keeps_its_id_and_holders() {
    let linked = managed(TestNode::local(Arc::default()));
    let (rig, node) = (&linked.rig, linked.id.as_str());
    node_own_skill(&linked, NODE_SKILL_TEXT);
    let (id, _) = create(rig, SKILL, OTHER_SKILL_NAME, files(SKILL_FILE, SKILL_TEXT));
    give(rig, library_entry(SKILL, &id), node);
    let before = revision_of(rig, &id);
    let import = |revision: &str, all_nodes: Option<bool>| {
        let mut sent = json!({
            "node": node,
            "kind": SKILL,
            "name": SKILL_NAME,
            "into": { "id": id, "revision": revision },
        });
        if let Some(all_nodes) = all_nodes {
            sent[ALL_NODES_FIELD] = json!(all_nodes);
        }
        rig.send(Method::POST, IMPORT_PATH, Some(sent))
    };

    let stale = import(BARE_STALE_REVISION, None);
    let with_switch = import(&before, Some(true));
    let replaced = import(&before, None);

    assert_eq!(
        stale.status,
        StatusCode::PRECONDITION_FAILED,
        "{}",
        stale.body
    );
    assert_eq!(kind_of(&stale), STALE_KIND);
    assert_eq!(
        with_switch.status,
        StatusCode::BAD_REQUEST,
        "{}",
        with_switch.body
    );
    assert_eq!(kind_of(&with_switch), INVALID_BODY_KIND);
    assert_eq!(replaced.status, StatusCode::OK, "{}", replaced.body);
    let reply = body(&replaced);
    assert_eq!(reply["id"], id);
    assert_eq!(reply["name"], OTHER_SKILL_NAME);
    assert_ne!(reply["revision"], before);
    assert_eq!(
        holders_via(rig, &id),
        [(node.to_owned(), ASSIGNED_VIA.to_owned())]
    );
    let read = rig.send(Method::GET, &entry_path(&id), None);
    assert_eq!(body(&read)["files"][0]["content"], NODE_SKILL_TEXT);
    assert_eq!(body(&read)[ALL_NODES_FIELD], false);
}

#[test]
fn an_import_into_the_hubs_own_entry_rewrites_its_file() {
    let linked = managed(TestNode::local(Arc::default()));
    let rig = &linked.rig;
    node_own_skill(&linked, NODE_SKILL_TEXT);
    let own = write_own(rig, Kind::Skill, OTHER_SKILL_NAME, SKILL_TEXT);

    let replaced = rig.send(
        Method::POST,
        IMPORT_PATH,
        Some(json!({
            "node": linked.id,
            "kind": SKILL,
            "name": SKILL_NAME,
            "into": { "id": own, "revision": revision_of(rig, &own) },
        })),
    );

    assert_eq!(replaced.status, StatusCode::OK, "{}", replaced.body);
    assert_eq!(body(&replaced)["id"], own);
    assert_eq!(
        fs::read_to_string(own_file(rig, Kind::Skill, OTHER_SKILL_NAME)).unwrap(),
        NODE_SKILL_TEXT
    );
}

fn post_bulk(rig: &Rig, revision: &str, sent: Value) -> Reply {
    at(
        rig,
        Method::POST,
        BULK_PATH,
        (IF_MATCH, revision),
        Some(sent),
    )
}

/// Runs a bulk action at the library's revision now.
fn bulk_now(rig: &Rig, sent: Value) -> Value {
    let reply = post_bulk(rig, &library_etag(rig), sent);
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(library_revision_in(&reply), entry_etag(&reply));
    body(&reply)
}

/// The library's revision a reply names, as `If-Match` names it.
fn library_revision_in(reply: &Reply) -> String {
    let revision = &body(reply)[LIBRARY_REVISION_FIELD];
    format!("\"{}\"", revision.as_str().unwrap())
}

/// Each id's result: whether it was done, and why not.
fn bulk_results(reply: &Value) -> Vec<(String, bool, Option<String>)> {
    reply["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|result| {
            (
                result["id"].as_str().unwrap().to_owned(),
                result["ok"].as_bool().unwrap(),
                result[KIND_FIELD].as_str().map(str::to_owned),
            )
        })
        .collect()
}

fn done(id: &str) -> (String, bool, Option<String>) {
    (id.to_owned(), true, None)
}

fn failed(id: &str, kind: &str) -> (String, bool, Option<String>) {
    (id.to_owned(), false, Some(kind.to_owned()))
}

/// A bulk action answers for each id alone: an entry with a problem, one
/// of the hub's own given to the hub, an unknown id and a stale delete fail
/// while the rest go through, and the hub's own entry deleted takes its
/// file with it.
#[test]
fn a_bulk_action_answers_for_each_entry() {
    let linked = managed(TestNode::local(Arc::default()));
    let (rig, node) = (&linked.rig, linked.id.as_str());
    let (skill, _) = create(rig, SKILL, SKILL_NAME, files(SKILL_FILE, SKILL_TEXT));
    let (command, _) = create(
        rig,
        COMMAND,
        COMMAND_NAME,
        single(COMMAND_NAME, COMMAND_TEXT),
    );
    let own = write_own(rig, Kind::Skill, OTHER_SKILL_NAME, SKILL_TEXT);
    let clashing = write_own(rig, Kind::Skill, SKILL_NAME, SKILL_TEXT);

    let assigned = bulk_now(
        rig,
        json!({ "action": "assign", "ids": [skill, own, clashing, UNKNOWN_ENTRY], "holders": [node, SELF_NODE] }),
    );

    assert_eq!(
        bulk_results(&assigned),
        [
            done(&skill),
            failed(&own, OWN_ENTRY),
            failed(&clashing, NAME_CLASH),
            failed(UNKNOWN_ENTRY, UNKNOWN_ENTRY_KIND),
        ]
    );
    assert_eq!(
        assigned["results"][1]["holders"],
        json!([
            { "holder": node, "outcome": ASSIGNED },
            { "holder": SELF_NODE, "outcome": REFUSED, "code": OWN_ENTRY },
        ])
    );
    assert_eq!(
        holding(&assignments(rig), node)["library"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let unassigned = bulk_now(
        rig,
        json!({ "action": "unassign", "ids": [skill], "holders": [node] }),
    );
    assert_eq!(bulk_results(&unassigned), [done(&skill)]);
    assert_eq!(
        unassigned["results"][0]["holders"],
        json!([{ "holder": node, "outcome": REMOVED }])
    );

    let stale = post_bulk(
        rig,
        STALE_REVISION,
        json!({ "action": "all_nodes_on", "ids": [skill] }),
    );
    assert_eq!(
        stale.status,
        StatusCode::PRECONDITION_FAILED,
        "{}",
        stale.body
    );
    assert_eq!(kind_of(&stale), STALE_KIND);
    let switched = bulk_now(
        rig,
        json!({ "action": "all_nodes_on", "ids": [skill, clashing] }),
    );
    assert_eq!(
        bulk_results(&switched),
        [done(&skill), failed(&clashing, NAME_CLASH)]
    );
    assert_eq!(listed(rig, &skill)[ALL_NODES_FIELD], true);
    assert_eq!(listed(rig, &clashing)[ALL_NODES_FIELD], false);
    let off = bulk_now(rig, json!({ "action": "all_nodes_off", "ids": [skill] }));
    assert_eq!(bulk_results(&off), [done(&skill)]);
    assert_eq!(listed(rig, &skill)[ALL_NODES_FIELD], false);

    let without_revisions = post_bulk(
        rig,
        &library_etag(rig),
        json!({ "action": "delete", "ids": [skill] }),
    );
    assert_eq!(
        without_revisions.status,
        StatusCode::BAD_REQUEST,
        "{}",
        without_revisions.body
    );
    let deleted = bulk_now(
        rig,
        json!({
            "action": "delete",
            "ids": [skill, command, own],
            "revisions": {
                skill.as_str(): BARE_STALE_REVISION,
                command.as_str(): revision_of(rig, &command),
                own.as_str(): revision_of(rig, &own),
            },
        }),
    );
    assert_eq!(
        bulk_results(&deleted),
        [failed(&skill, STALE_KIND), done(&command), done(&own)]
    );
    assert_eq!(deleted["results"][2]["file_deleted"], true);
    assert_eq!(deleted["results"][2]["withdrawn"], json!([node]));
    assert!(deleted["results"][1].get("file_deleted").is_none());
    assert!(!own_file(rig, Kind::Skill, OTHER_SKILL_NAME).exists());
    assert_eq!(listed(rig, &skill)["id"], skill);
}

fn zip_of(path: &str, text: &str) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    writer
        .start_file(path, SimpleFileOptions::default())
        .unwrap();
    writer.write_all(text.as_bytes()).unwrap();
    writer.finish().unwrap().into_inner()
}

fn post_zip(rig: &Rig, archive: Vec<u8>) -> Reply {
    rig.hub.send(Method::POST, UNPACK_PATH, |request| {
        request
            .bearer_auth(&rig.token)
            .header(CONTENT_TYPE, ZIP_MEDIA_TYPE)
            .body(archive)
    })
}

/// An upload is read into proposed entries, a folder's files as JSON or a
/// zip, and nothing is saved; a zip that climbs out of itself is refused.
#[test]
fn an_upload_is_unpacked_into_proposed_entries() {
    let rig = Rig::start();
    let folder = rig.send(
        Method::POST,
        UNPACK_PATH,
        Some(json!({ "files": [
            { "path": format!("{SKILL_NAME}/{SKILL_FILE}"), "content": STANDARD.encode(SKILL_TEXT) },
            { "path": NOTES_FILE.replace(MD, TEXT_EXTENSION), "content": STANDARD.encode(NOTES_TEXT) },
        ] })),
    );
    let zipped = post_zip(
        &rig,
        zip_of(&format!("{PROFILES_DIR}/{PROFILE_NAME}{MD}"), PROFILE_TEXT),
    );
    let climbing = post_zip(&rig, zip_of(CLIMBING_PATH, COMMAND_TEXT));

    assert_eq!(folder.status, StatusCode::OK, "{}", folder.body);
    let unpacked = body(&folder);
    assert_eq!(unpacked["entries"][0][KIND_FIELD], SKILL);
    assert_eq!(unpacked["entries"][0]["name"], SKILL_NAME);
    assert_eq!(unpacked["entries"][0]["guess"], CERTAIN);
    assert_eq!(unpacked["entries"][0]["files"][0]["content"], SKILL_TEXT);
    assert_eq!(unpacked["entries"][0]["problems"], json!([]));
    assert_eq!(
        unpacked["skipped"][0]["path"],
        NOTES_FILE.replace(MD, TEXT_EXTENSION)
    );
    assert_eq!(zipped.status, StatusCode::OK, "{}", zipped.body);
    assert_eq!(body(&zipped)["entries"][0][KIND_FIELD], PROFILE);
    assert_eq!(
        climbing.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        climbing.body
    );
    assert_eq!(kind_of(&climbing), INVALID_ARCHIVE_KIND);
    assert_eq!(
        body(&rig.send(Method::GET, LIBRARY_PATH_ON_HUB, None))["entries"],
        json!([])
    );
}

/// Puts a copy of the hub's own skill `name`, holding `text`, in place of
/// the skill's directory, as a copy made beside it and moved over it would.
fn replace_own_skill_dir(rig: &Rig, name: &str, text: &str) {
    let file = own_file(rig, Kind::Skill, name);
    let dir = file.parent().unwrap();
    let staged = dir.with_extension(STAGED_EXTENSION);
    fs::create_dir_all(&staged).unwrap();
    fs::write(staged.join(SKILL_FILE), text).unwrap();
    fs::remove_dir_all(dir).unwrap();
    fs::rename(&staged, dir).unwrap();
}

/// One of the hub's own entries replaced by another file of its name keeps
/// its holders and its All managed nodes switch while the hub watched it,
/// as an editor saves, and loses them once a hub opens on it, since it
/// changed while no hub watched.
#[test_case(true ; "while_no_hub_watched")]
#[test_case(false ; "while_the_hub_watched")]
fn an_own_entry_replaced_keeps_its_holders_only_while_watched(reopened: bool) {
    let linked = managed(TestNode::local(Arc::default()));
    let (rig, node) = (&linked.rig, linked.id.as_str());
    let skill = write_own(rig, Kind::Skill, SKILL_NAME, SKILL_TEXT);
    give(rig, library_entry(SKILL, &skill), node);
    all_nodes(rig, &skill, true);

    replace_own_skill_dir(rig, SKILL_NAME, EDITED_SKILL_TEXT);
    if reopened {
        drop(link_hub(rig.hub.state_dir.persistent_path()));
    }

    let kept = !reopened;
    assert_eq!(listed(rig, &skill)[ALL_NODES_FIELD], kept);
    let held = match kept {
        true => json!([skill]),
        false => json!([]),
    };
    assert_eq!(holding(&assignments(rig), node)["library"], held);
}

/// An own entry deleted while its holder was offline is taken off it, and
/// one written later under its name is another entry the holder never
/// takes once back.
#[test]
fn an_own_entry_written_again_while_its_holder_was_offline_is_not_given_it() {
    let Linked {
        rig,
        node,
        open,
        id,
    } = syncing();
    let skill = write_own(&rig, Kind::Skill, SKILL_NAME, SKILL_TEXT);
    given(&rig, &skill, &id);
    node.lose(open);
    until_syncing(&rig, &id, false);

    fs::remove_dir_all(own_file(&rig, Kind::Skill, SKILL_NAME).parent().unwrap()).unwrap();
    let read = rig.send(Method::GET, LIBRARY_PATH_ON_HUB, None);
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    write_own(&rig, Kind::Skill, SKILL_NAME, EDITED_SKILL_TEXT);
    let _open = node.reconnect(&rig.hub).unwrap();

    until_held(&rig, &id, &[]);
    assert_eq!(holding(&assignments(&rig), &id)["library"], json!([]));
    assert!(!node_skill(node.root()).exists());
}

/// A rename onto the id of an own entry deleted outside Caudra, whose
/// holders no read took it off yet, gives the renamed entry only its own.
#[test]
fn renaming_an_own_entry_onto_the_id_of_one_gone_takes_none_of_its_holders() {
    let linked = managed(TestNode::local(Arc::default()));
    let (rig, node) = (&linked.rig, linked.id.as_str());
    let kept = write_own(rig, Kind::Skill, SKILL_NAME, SKILL_TEXT);
    let gone = write_own(rig, Kind::Skill, RENAMED, SKILL_TEXT);
    give(rig, library_entry(SKILL, &gone), node);
    all_nodes(rig, &gone, true);
    let revision = etag_of(rig, &kept);
    fs::remove_dir_all(own_file(rig, Kind::Skill, RENAMED).parent().unwrap()).unwrap();

    let renamed = replace(
        rig,
        &kept,
        &revision,
        json!({ "files": files(SKILL_FILE, SKILL_TEXT), "rename": RENAMED }),
    );

    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
    assert_eq!(body(&renamed)["id"], gone);
    assert_eq!(body(&renamed)[ALL_NODES_FIELD], false);
    assert_eq!(holding(&assignments(rig), node)["library"], json!([]));
}

/// The library's revision moves with who holds its entries and with the
/// hub's own entries' files, so a bulk action sent at a revision read
/// before either changes nothing, and an entry sent at a revision it no
/// longer reads at is refused alone.
#[test]
fn a_bulk_action_at_a_stale_library_revision_changes_nothing() {
    let linked = managed(TestNode::local(Arc::default()));
    let (rig, node) = (&linked.rig, linked.id.as_str());
    let (skill, _) = create(rig, SKILL, SKILL_NAME, files(SKILL_FILE, SKILL_TEXT));
    let own = write_own(rig, Kind::Command, COMMAND_NAME, COMMAND_TEXT);
    assert_eq!(listed(rig, &skill)[ALL_NODES_FIELD], false);
    let read = library_etag(rig);

    let assigned = post_bulk(
        rig,
        &read,
        json!({ "action": "assign", "ids": [skill], "holders": [node] }),
    );
    let unassigned = post_bulk(
        rig,
        &read,
        json!({ "action": "unassign", "ids": [skill], "holders": [node] }),
    );

    assert_eq!(assigned.status, StatusCode::OK, "{}", assigned.body);
    assert_eq!(
        unassigned.status,
        StatusCode::PRECONDITION_FAILED,
        "{}",
        unassigned.body
    );
    assert_eq!(kind_of(&unassigned), STALE_KIND);
    assert_eq!(holding(&assignments(rig), node)["library"], json!([skill]));

    let before_edit = library_etag(rig);
    write_own(rig, Kind::Command, COMMAND_NAME, EDITED_COMMAND_TEXT);
    let after_edit = post_bulk(
        rig,
        &before_edit,
        json!({ "action": "all_nodes_on", "ids": [skill] }),
    );
    assert_eq!(
        after_edit.status,
        StatusCode::PRECONDITION_FAILED,
        "{}",
        after_edit.body
    );
    assert_eq!(listed(rig, &skill)[ALL_NODES_FIELD], false);

    let reviewed = bulk_now(
        rig,
        json!({
            "action": "all_nodes_on",
            "ids": [skill, own],
            "revisions": { skill.as_str(): BARE_STALE_REVISION },
        }),
    );
    assert_eq!(
        bulk_results(&reviewed),
        [failed(&skill, STALE_KIND), done(&own)]
    );
    assert_eq!(listed(rig, &skill)[ALL_NODES_FIELD], false);
}

/// Each change answers the library's revision it left, the one a read of
/// the library answers next.
#[test]
fn each_change_answers_the_library_revision_it_left() {
    let rig = Rig::start();
    let left = |reply: &Reply| {
        assert!(reply.status.is_success(), "{}", reply.body);
        assert_eq!(library_revision_in(reply), library_etag(&rig));
    };
    let created = post_entry(
        &rig,
        SKILL,
        SKILL_NAME,
        files(SKILL_FILE, SKILL_TEXT),
        Some(ANY_REVISION),
    );
    left(&created);
    let id = body(&created)["id"].as_str().unwrap().to_owned();
    let replaced = replace(
        &rig,
        &id,
        &entry_etag(&created),
        json!({ "files": files(SKILL_FILE, EDITED_SKILL_TEXT) }),
    );
    left(&replaced);
    let own = write_own(&rig, Kind::Command, COMMAND_NAME, COMMAND_TEXT);
    left(&replace(
        &rig,
        &own,
        &etag_of(&rig, &own),
        json!({ "files": single(COMMAND_NAME, EDITED_COMMAND_TEXT) }),
    ));
    left(&delete(&rig, &id, &entry_etag(&replaced)));
}

/// A node takes at most so many entries: an assignment or an All managed
/// nodes switch that would give one more is refused, while one that gives
/// a node an entry it holds already goes through.
#[test]
fn a_change_that_would_give_a_node_more_entries_than_it_takes_is_refused() {
    let linked = managed(TestNode::local(Arc::default()));
    let (rig, node) = (&linked.rig, linked.id.as_str());
    let (assigned, _) = create(rig, SKILL, SKILL_NAME, files(SKILL_FILE, SKILL_TEXT));
    let (more, _) = create(
        rig,
        SKILL,
        OTHER_SKILL_NAME,
        files(SKILL_FILE, EDITED_SKILL_TEXT),
    );
    give(rig, library_entry(SKILL, &assigned), node);
    links(rig)
        .hub_library
        .save(|stored| {
            stored
                .all_nodes
                .extend((1..MAX_ENTRIES).map(|_| LibraryEntryId::generate().to_string()));
            Ok::<(), LibraryStoreError>(())
        })
        .unwrap();

    let switched = switch_all_nodes(rig, &more, &library_etag(rig), true);
    let given = give(rig, library_entry(SKILL, &more), node);

    assert_eq!(switched.status, StatusCode::CONFLICT, "{}", switched.body);
    assert_eq!(kind_of(&switched), TOO_MANY_KIND);
    assert_eq!(
        outcomes(&given),
        [outcome(node, REFUSED, Some(TOO_MANY_KIND))]
    );
    all_nodes(rig, &assigned, true);
}

/// Imported into an entry of another name, a node's skill whose
/// frontmatter names it takes the entry's name, in the library's entries
/// and the hub's own alike.
#[test_case(false ; "kept")]
#[test_case(true ; "own")]
fn an_import_into_an_entry_of_another_name_renames_its_frontmatter(own: bool) {
    let linked = managed(TestNode::local(Arc::default()));
    let rig = &linked.rig;
    node_own_skill(&linked, NAMED_NODE_SKILL_TEXT);
    let id = match own {
        true => write_own(rig, Kind::Skill, OTHER_SKILL_NAME, SKILL_TEXT),
        false => create(rig, SKILL, OTHER_SKILL_NAME, files(SKILL_FILE, SKILL_TEXT)).0,
    };

    let replaced = rig.send(
        Method::POST,
        IMPORT_PATH,
        Some(json!({
            "node": linked.id,
            "kind": SKILL,
            "name": SKILL_NAME,
            "into": { "id": id, "revision": revision_of(rig, &id) },
        })),
    );

    assert_eq!(replaced.status, StatusCode::OK, "{}", replaced.body);
    let read = rig.send(Method::GET, &entry_path(&id), None);
    assert_eq!(body(&read)["files"][0]["content"], RENAMED_NODE_SKILL_TEXT);
}

/// An own skill whose files no skill takes is withheld alone, and the rest
/// of the library lists as it reads.
#[test]
fn an_own_skill_of_a_layout_no_skill_takes_is_withheld_alone() {
    let rig = Rig::start();
    let unlaid = write_own(&rig, Kind::Skill, SKILL_NAME, SKILL_TEXT);
    let healthy = write_own(&rig, Kind::Skill, OTHER_SKILL_NAME, SKILL_TEXT);
    let skill_dir = own_file(&rig, Kind::Skill, SKILL_NAME);
    fs::write(skill_dir.parent().unwrap().join(UNLAID_FILE), NOTES_TEXT).unwrap();

    assert_eq!(
        listed(&rig, &unlaid)["problem"][KIND_FIELD],
        INVALID_PROBLEM
    );
    assert!(listed(&rig, &healthy).get("problem").is_none());
}

/// A directory of the hub's own entries that does not list takes nothing
/// off a holder: only a read that lists it whole says an entry is gone.
#[cfg(unix)]
#[test]
fn an_own_directory_that_does_not_list_takes_nothing_off_its_holders() {
    let linked = managed(TestNode::local(Arc::default()));
    let (rig, node) = (&linked.rig, linked.id.as_str());
    let skill = write_own(rig, Kind::Skill, SKILL_NAME, SKILL_TEXT);
    give(rig, library_entry(SKILL, &skill), node);
    let own_skills = own_file(rig, Kind::Skill, SKILL_NAME)
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_owned();
    let set_mode = |mode| {
        fs::set_permissions(&own_skills, fs::Permissions::from_mode(mode)).unwrap();
    };
    set_mode(UNREADABLE_MODE);
    if fs::read_dir(&own_skills).is_ok() {
        set_mode(READABLE_MODE);
        return;
    }

    let read = rig.send(Method::GET, LIBRARY_PATH_ON_HUB, None);
    set_mode(READABLE_MODE);

    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    assert_eq!(holding(&assignments(rig), node)["library"], json!([skill]));
}
