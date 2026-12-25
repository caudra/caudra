//! The space a `session/new` works in: the one its client named, else General.

use std::path::Path;

use caudra_storage::StateDir;
use caudra_storage::id::SpaceId;
use caudra_storage::sessions::{PermissionMode, SessionDatabase};
use caudra_storage::spaces::limits::Limits;
use caudra_storage::spaces::{ALL_SPACES, GENERAL, NewSpace};
use serde_json::{Value, json};
use test_case::test_case;

use super::methods::SESSION_NEW;
use super::{Client, Reply, isolated, params};
use crate::AcpParams;
use crate::lifecycle::{META_MODEL, META_SPACE, SPACE_NOT_AN_ID};
use crate::methods::{PERMISSIONS_CONFIG_ID, permission_mode_id};
use crate::test_support::{OFFLINE_SPEC, SELECTED_SPEC};
use crate::translate::META_NAMESPACE;

const PROJECT: &str = "spaces";
const SPACE: &str = "Release";
const ACTOR: &str = "test";
const MODEL_CATEGORY: &str = "model";
const PROMPT: &str = "Say hello.";
const REPLY: &str = "Hello.";
const MODEL_BLOCKED: &str = "The space \"Release\" blocks the model openai/gpt-5.6-sol";

/// A space whose agents may chat with `model` alone.
fn space_with(model: &str) -> SpaceId {
    let limits = json!({"models": {"chat": {"only": [model]}}});
    let space = NewSpace {
        name: SPACE.to_owned(),
        parent: ALL_SPACES,
        limits: serde_json::from_value::<Limits>(limits).unwrap(),
        default_mode: None,
    };
    database().spaces().create(space, ACTOR).unwrap().id
}

fn database() -> SessionDatabase {
    SessionDatabase::open_state(&StateDir::resolve().unwrap()).unwrap()
}

fn start(client: &mut Client, cwd: &Path, meta: Value) -> Value {
    let id = client.request(
        SESSION_NEW,
        json!({"cwd": cwd, "mcpServers": [], "_meta": {META_NAMESPACE: meta}}),
    );
    client.response(id)
}

/// The option of the session just `started` whose `key` is `named`.
fn option<'a>(started: &'a Value, key: &str, named: &str) -> &'a Value {
    let options = started["result"]["configOptions"].as_array().unwrap();
    options.iter().find(|option| option[key] == named).unwrap()
}

fn space_after_a_turn(client: &mut Client, sid: &Value) -> Option<SpaceId> {
    let id = client.prompt(sid, PROMPT);
    client.response(id);
    let session = sid.as_str().unwrap().parse().unwrap();
    database().spaces().session_space(session).unwrap()
}

#[test]
fn a_session_works_in_the_space_its_client_named() {
    isolated(|| {
        let space = space_with(OFFLINE_SPEC);
        let mut client = Client::opening_on(OFFLINE_SPEC);
        client.initialize();
        let (cwd, script) = client.project(PROJECT);

        let started = start(&mut client, &cwd, json!({META_SPACE: space}));

        let sid = &started["result"]["sessionId"];
        script.reply(Reply::Text(REPLY));
        assert_eq!(space_after_a_turn(&mut client, sid), Some(space));
    });
}

#[test]
fn a_session_works_in_general_when_nobody_named_a_space() {
    isolated(|| {
        space_with(OFFLINE_SPEC);
        let mut client = Client::start();
        client.initialize();
        let (cwd, script) = client.project(PROJECT);

        let started = start(&mut client, &cwd, json!({}));

        let sid = &started["result"]["sessionId"];
        script.reply(Reply::Text(REPLY));
        assert_eq!(space_after_a_turn(&mut client, sid), Some(GENERAL));
    });
}

#[test]
fn a_session_offers_only_the_models_its_space_allows() {
    isolated(|| {
        let space = space_with(OFFLINE_SPEC);
        let mut client = Client::opening_on(OFFLINE_SPEC);
        client.initialize();
        let (cwd, _script) = client.project(PROJECT);

        let started = start(&mut client, &cwd, json!({META_SPACE: space}));

        let model = option(&started, "category", MODEL_CATEGORY);
        assert_eq!(model["currentValue"], OFFLINE_SPEC);
        let offered: Vec<&str> = model["options"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|entry| match entry["options"].as_array() {
                Some(group) => group.as_slice(),
                None => std::slice::from_ref(entry),
            })
            .filter_map(|entry| entry["value"].as_str())
            .collect();
        assert_eq!(offered, [OFFLINE_SPEC]);
    });
}

#[test_case(None, PermissionMode::Yolo; "the_one_of_its_space")]
#[test_case(Some(PermissionMode::Auto), PermissionMode::Auto; "the_one_its_server_was_started_with")]
fn a_session_starts_in_the_permission_mode(
    started_with: Option<PermissionMode>,
    expected: PermissionMode,
) {
    isolated(|| {
        let space = space_with(OFFLINE_SPEC);
        database()
            .spaces()
            .update(space, None, ACTOR, |space| {
                space.default_mode = Some(PermissionMode::Yolo);
            })
            .unwrap();
        let mut client = Client::serving(|models| AcpParams {
            permission_mode: started_with,
            ..params(OFFLINE_SPEC, models)
        });
        client.initialize();
        let (cwd, _script) = client.project(PROJECT);

        let started = start(&mut client, &cwd, json!({META_SPACE: space}));

        let mode = option(&started, "id", PERMISSIONS_CONFIG_ID);
        assert_eq!(mode["currentValue"], permission_mode_id(&expected));
    });
}

#[test_case(|_| json!({META_SPACE: "somewhere"}), SPACE_NOT_AN_ID; "not_an_id")]
#[test_case(
    |space| json!({META_SPACE: space, META_MODEL: SELECTED_SPEC}),
    MODEL_BLOCKED;
    "a_model_the_space_blocks"
)]
fn a_start_its_space_cannot_take_is_refused(meta: fn(SpaceId) -> Value, reason: &str) {
    isolated(|| {
        let space = space_with(OFFLINE_SPEC);
        let mut client = Client::opening_on(OFFLINE_SPEC);
        client.initialize();
        let (cwd, _script) = client.project(PROJECT);

        let refused = start(&mut client, &cwd, meta(space));

        assert_eq!(refused["error"]["data"], reason, "{refused}");
    });
}
