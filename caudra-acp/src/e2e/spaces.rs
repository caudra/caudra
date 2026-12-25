//! The space a `session/new` works in: the one its client named, else General. And the sessions of
//! a space that a `session/list` answers.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use caudra_agent::{StoredSession, projects};
use caudra_config::limits::{Blocked, LevelOwner, LimitPart, ModelUse, Refusal};
use caudra_providers::timing::timed_for_tests;
use caudra_storage::StateDir;
use caudra_storage::id::SpaceId;
use caudra_storage::project_registry::DecidedBy;
use caudra_storage::sessions::{PermissionMode, SessionDatabase};
use caudra_storage::spaces::limits::Limits;
use caudra_storage::spaces::{ALL_SPACES, GENERAL, NewSpace};
use serde_json::{Value, json};
use test_case::test_case;

use super::methods::{SESSION_LIST, SESSION_NEW};
use super::{Client, Host, Models, Reply, ScriptedModel, isolated, params, runtime_for};
use crate::errors::{
    CONFIRM_PROJECT_KIND, DATA_DETAILS, DATA_KIND, DATA_REFUSAL, LIMIT_REFUSED_KIND,
};
use crate::lifecycle::{META_MODEL, META_SPACE, SPACE_NOT_AN_ID};
use crate::methods::{PERMISSIONS_CONFIG_ID, permission_mode_id};
use crate::observe::SESSION_OBSERVE;
use crate::outbound::TURN_ENDED_METHOD;
use crate::server::CONNECTION_BUDGET_BYTES;
use crate::test_support::{CLIENT_SPACE, OFFLINE_SPEC, SELECTED_SPEC, client_space};
use crate::translate::META_NAMESPACE;
use crate::{AcpParams, AcpRuntime, locked};

const PROJECT: &str = "spaces";
const STORED_CWD: &str = "/project";
const SPACE: &str = "Release";
/// A space inside [`SPACE`].
const INNER: &str = "Hotfix";
const ACTOR: &str = "test";
const MODEL_CATEGORY: &str = "model";
const PROMPT: &str = "Say hello.";
const REPLY: &str = "Hello.";
const MODEL_BLOCKED: &str = "The space \"Release\" blocks the model openai/gpt-5.6-sol";
const PROVIDER: &str = "openai";
const ACCOUNT: &str = "openai:work";
const ACCOUNT_BLOCKED: &str = "The space \"Release\" blocks the provider account openai:work";

/// Limits that let agents chat with `model` alone.
fn only(model: &str) -> Limits {
    serde_json::from_value(json!({"models": {"chat": {"only": [model]}}})).unwrap()
}

/// A space whose agents may chat with `model` alone.
fn space_with(model: &str) -> SpaceId {
    create(SPACE, ALL_SPACES, only(model))
}

fn create(name: &str, parent: SpaceId, limits: Limits) -> SpaceId {
    let space = NewSpace {
        name: name.to_owned(),
        parent,
        limits,
        default_mode: None,
    };
    database().spaces().create(space, ACTOR).unwrap().id
}

/// A session of `cwd` stored in `space`.
fn stored(space: Option<SpaceId>, cwd: &str) -> String {
    let mut session = StoredSession::new(OFFLINE_SPEC, cwd);
    session.set_space(space);
    database().save(&session, None).unwrap();
    session.id.to_string()
}

/// Params whose sessions ask their space before each request, as they do of every real provider.
fn asking_first(models: &Models) -> AcpParams {
    let scripted = Arc::clone(models);
    AcpParams {
        runtime_resolver: Arc::new(move |cwd| {
            let runtime = runtime_for(&scripted, &cwd)?;
            let model = ScriptedModel::clone(&locked(&scripted)[&cwd]);
            Ok(AcpRuntime {
                provider: Some(timed_for_tests(PROVIDER, Box::new(model)).into()),
                ..runtime
            })
        }),
        ..params(SELECTED_SPEC, models)
    }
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

/// The sessions that a `session/list` asked with `meta` answers, each with what it says of its
/// space.
fn listed(client: &mut Client, meta: Value) -> BTreeMap<String, Option<Value>> {
    let id = client.request(SESSION_LIST, json!({"_meta": {META_NAMESPACE: meta}}));
    let answer = client.response(id);
    let rows = answer["result"]["sessions"].as_array().unwrap();
    rows.iter()
        .map(|row| {
            let space = row["_meta"][META_NAMESPACE].get(META_SPACE);
            let id = row["sessionId"].as_str().unwrap();
            (id.to_owned(), space.cloned())
        })
        .collect()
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

/// A folder whose project Caudra only guessed starts nothing until the user says whether it is
/// that project. The answer names what the web page needs to ask, and the folder as the machine
/// knows it.
#[test_case(|client, cwd| start(client, cwd, json!({})); "a_new_session")]
#[test_case(
    |client, cwd| client.load(&json!(stored(None, &cwd.to_string_lossy())), cwd).pop().unwrap();
    "a_stored_session_nobody_decided_the_space_of"
)]
fn an_unconfirmed_folder_answers_what_to_ask(open: fn(&mut Client, &Path) -> Value) {
    isolated(|| {
        let state = StateDir::resolve().unwrap();
        let mut client = Client::start();
        client.initialize();
        let (cwd, _script) = client.project(PROJECT);
        let space = client_space(&state, &cwd);
        let folder = database().project_registry().bindings().unwrap().remove(0);
        let project = folder.decision.project.unwrap();
        projects::bind(&state, &cwd, project, DecidedBy::Auto).unwrap();

        let refused = open(&mut client, &cwd);

        let error = &refused["error"];
        assert_eq!(
            error["data"],
            json!({
                DATA_DETAILS: error["message"],
                DATA_KIND: CONFIRM_PROJECT_KIND,
                "folder": folder.root,
                "localId": folder.local_id,
                "project": { "id": project, "name": CLIENT_SPACE },
                "space": { "id": space, "path": CLIENT_SPACE },
            }),
            "{refused}"
        );
    });
}

#[test]
fn a_list_of_a_space_holds_its_inner_spaces() {
    isolated(|| {
        let outer = create(SPACE, ALL_SPACES, Limits::default());
        let inner = create(INNER, outer, Limits::default());
        let saved = |space| stored(space, STORED_CWD);
        let in_outer = (saved(Some(outer)), Some(json!(outer)));
        let in_inner = (saved(Some(inner)), Some(json!(inner)));
        let in_general = (saved(Some(GENERAL)), None);
        let undecided = (saved(None), Some(Value::Null));
        let mut client = Client::start();
        client.initialize();

        let everywhere = listed(&mut client, json!({}));
        let [of_outer, of_inner, of_general] =
            [outer, inner, GENERAL].map(|space| listed(&mut client, json!({META_SPACE: space})));

        assert_eq!(of_inner, BTreeMap::from([in_inner.clone()]));
        assert_eq!(
            of_outer,
            BTreeMap::from([in_outer.clone(), in_inner.clone()])
        );
        assert_eq!(of_general, BTreeMap::from([in_general.clone()]));
        assert_eq!(
            everywhere,
            BTreeMap::from([in_outer, in_inner, in_general, undecided])
        );
    });
}

/// A turn that ends on a refusal names it to its sender and to whoever observes the session.
#[test_case(only(OFFLINE_SPEC), LimitPart::Model(ModelUse::Chat), SELECTED_SPEC, MODEL_BLOCKED; "a_model")]
#[test_case(Limits::default(), LimitPart::ProviderAccount, ACCOUNT, ACCOUNT_BLOCKED; "a_provider_account")]
fn a_blocked_model_ends_the_turn_with_its_refusal(
    limits: Limits,
    part: LimitPart,
    item: &str,
    sentence: &str,
) {
    isolated(|| {
        let space = space_with(SELECTED_SPEC);
        let blocked = |part, item: &str| {
            Refusal::Blocked(Blocked {
                part,
                item: item.to_owned(),
                by: LevelOwner::Space {
                    id: space,
                    name: SPACE.to_owned(),
                },
            })
        };
        let host = Host::start_with(CONNECTION_BUDGET_BYTES, asking_first);
        let mut client = host.connect();
        let (cwd, script) = client.project(PROJECT);
        let started = start(&mut client, &cwd, json!({META_SPACE: space}));
        let sid = &started["result"]["sessionId"];
        let mut observer = host.connect();
        let observing = observer.request(SESSION_OBSERVE, json!({"sessionId": sid}));
        observer.response(observing);
        database()
            .spaces()
            .update(space, None, ACTOR, |space| space.limits = limits)
            .unwrap();
        script.reply(Reply::Refused(blocked(LimitPart::ProviderAccount, ACCOUNT)));

        let prompt = client.prompt(sid, PROMPT);
        let error = client.response(prompt)["error"].take();
        let ended = observer.until(|frame| frame["method"] == TURN_ENDED_METHOD);

        assert_eq!(error["message"], sentence, "{error}");
        assert_eq!(
            error["data"],
            json!({
                DATA_DETAILS: sentence,
                DATA_KIND: LIMIT_REFUSED_KIND,
                DATA_REFUSAL: blocked(part, item),
            })
        );
        assert_eq!(ended.last().unwrap()["params"]["error"], error);
        host.shutdown();
    });
}
