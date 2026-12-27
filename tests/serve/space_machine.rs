//! A hub and a machine that it manages, each with a server of its own.

use std::path::PathBuf;

use http::Method;
use serde_json::{Value, json};

use super::session_holders::Acp;
use super::space_hub::{DONE, Hub, MODEL, OWNER, ScriptedModel, Step, add_project, run};
use super::{Home, ID_FIELD, Server, eventually};

const NODES: &str = "/api/nodes";
const INVITATIONS: &str = "/api/nodes/invitations";
const REMOTE: &str = "remote";
const STUDIO: &str = "studio";
const PRIVATE_UMASK: libc::mode_t = 0o077;
const PROMPT: &str = "Look around.";
const TASK: &str = "Survey";
const PAUSED: &str = "is paused";
/// The first request of the turn, the one of its task, and the one after the task started.
const REQUESTS: usize = 3;
const NEVER_SYNCED: &str = "the machine's project never reached the hub";
const NEVER_APPLIED: &str = "the machine never applied the spaces of the hub";
const NEVER_ASKED: &str = "the turn and its task never asked the model";

/// A machine whose project [`STUDIO`] is in a space of the hub that manages it.
struct Machine {
    id: String,
    folder: PathBuf,
    model: ScriptedModel,
    _node: Server,
    _home: Home,
}

impl Machine {
    fn linked(hub: &Hub, space: &str) -> Self {
        let home = Home::in_short_dir();
        let model = Hub::scripted(&home, false);
        let folder = add_project(&home, STUDIO);
        let invitation = hub.browser.json(Method::POST, INVITATIONS, None);
        let url = invitation["urls"][0].as_str().expect("an invitation");
        run(&mut home.caudra(&["link", url, "--pair-only"]));
        let mut node = home.caudra(&["node", "--root"]);
        node.arg(&folder);
        let node = Home::spawn(node, None);
        eventually(NEVER_SYNCED, || {
            let projects = hub.database().project_registry().list().expect("projects");
            projects.iter().any(|project| project.name == STUDIO)
        });
        run(&mut hub.space(&["move", "project", STUDIO, space]));
        Self {
            id: until_applied(hub),
            folder,
            model,
            _node: node,
            _home: home,
        }
    }
}

/// Waits until the machine of `hub` applied its spaces as they are now, and answers its ID.
fn until_applied(hub: &Hub) -> String {
    let revision = hub.database().spaces().revision().expect("spaces");
    let applied = json!({"confirmed": revision, "blocked": null});
    let mut machine = Value::Null;
    eventually(NEVER_APPLIED, || {
        let nodes = hub.browser.json(Method::GET, NODES, None);
        let mut nodes = nodes.as_array().expect("nodes").iter();
        machine = nodes
            .find(|node| node["kind"] == REMOTE)
            .expect("the machine")
            .clone();
        machine["spaces"] == applied
    });
    machine[ID_FIELD].as_str().expect("an ID").to_owned()
}

/// Another process of the hub's machine pauses and resumes the space, so work on the machine hears
/// of either only through the spaces that it reads there.
#[test]
fn a_pause_on_the_hub_stops_work_on_the_machine() {
    // SAFETY: `umask` only sets which files this process and its children may share.
    unsafe { libc::umask(PRIVATE_UMASK) };
    let hub = Hub::start();
    let machine = Machine::linked(&hub, OWNER);
    let mut acp = Acp::on(&hub.runtime, &hub.browser, &machine.id);
    let session = acp.create_with(&machine.folder, json!({"caudra": {"model": MODEL}}));
    let task = json!({"description": TASK, "prompt": PROMPT, "background": true});
    machine
        .model
        .play([Step::call("task", task), Step::Silence, Step::Silence]);
    acp.begin(&session, PROMPT);
    eventually(NEVER_ASKED, || machine.model.requests().len() == REQUESTS);

    run(&mut hub.space(&["pause", OWNER]));

    let ended = acp.ended();
    assert!(ended.to_string().contains(PAUSED), "{ended}");
    machine.model.until_given_up();
    until_applied(&hub);
    assert_eq!(machine.model.requests().len(), REQUESTS);

    run(&mut hub.space(&["resume", OWNER]));

    acp.until(|_, answer| answer.contains(DONE));
}
