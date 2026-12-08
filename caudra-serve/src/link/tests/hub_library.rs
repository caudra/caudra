//! The hub library: entries kept at the revision of their files, names unique
//! per kind, copied in from a node's own library, and given to nodes and to
//! the hub itself, whose own hub-managed directory takes up each change at
//! once and loads each entry as `hub:<name>`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use caudra_agent::command::hub_commands;
use caudra_agent::prompt::profile::PromptProfileCatalog;
use caudra_agent::tools::native::skill::{SKILL_FILE, SkillScope, SkillTool};
use caudra_storage::hub_managed::{SKILLS_DIR, hub_managed_dir, hub_name};
use http::header::{ETAG, IF_MATCH, IF_NONE_MATCH};
use http::{HeaderName, Method, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::hub_assignments::{
    ASSIGNED, REFUSED, assignments, body, change, change_now, holding, nodes, outcome, outcomes,
};
use super::hub_credentials::{etag, managed};
use super::{KIND_FIELD, Linked, Rig, TestNode};
use crate::link::hub_env::NAME_CONFLICT_KIND;
use crate::link::hub_library::UNKNOWN_ENTRY_KIND;
use crate::manage::library::{LIBRARY_PATH, test_library_roots};
use crate::node::SELF_NODE;
use crate::precondition::{REVISION_REQUIRED_KIND, STALE_KIND};
use crate::test_server::Reply;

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
    let project = TempDir::new().unwrap();
    let roots = test_library_roots(rig.hub.state_dir.persistent_path());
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
/// refused, while another kind may share it.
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
    create(&rig, COMMAND, SKILL_NAME, single(SKILL_NAME, COMMAND_TEXT));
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
