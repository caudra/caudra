//! A browser's ACP socket that names a session reaches the process that
//! holds it over a channel kept to that session. The node admits such a
//! channel only for a session it shows its hub, and refuses what reaches
//! past it. A socket that names none reaches the node as before.

use std::sync::Arc;

use caudra_config::LinkService;
use caudra_link::CloseCode;
use caudra_storage::id::SessionId;
use caudra_storage::sessions::{Session, SessionDatabase};
use http::StatusCode;
use serde_json::{Value, json};

use super::headless::{parts, run, state_dir};
use super::{
    Agent, HUB_LABEL, INITIALIZE, INSTANCE_FIELD, Linked, MODEL, NEW_SESSION, NO_METHOD, PROMPT,
    PROTOCOL_VERSION, Probe, Rig, Showing, TestNode, eventually,
};
use crate::acp_socket::NOT_A_SESSION;
use crate::link::acp_scope::OTHER_SESSION;
use crate::link::dial::LinkStore;
use crate::link::headless::pair_hub;
use crate::sessions::tests::Message;
use crate::test_server::private_dir;

const SESSION_FIELD: &str = "session";
const LOAD: &str = "session/load";
const NOT_AN_ID: &str = "not-a-session";
const NEVER_HEARD: &str = "the node never took the ACP channels the hub opened";
const STILL_TOOK: &str = "the node took a channel for a session it does not show";

fn request(id: u64, method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

/// What the request `id` among `heard` was answered with.
fn answer(heard: &[Value], id: u64) -> &Value {
    heard.iter().find(|frame| frame["id"] == id).unwrap()
}

#[test]
fn a_node_accepts_a_scoped_socket_for_a_saved_session_after_startup() {
    let rig = Rig::start();
    let state = private_dir();
    let storage = state_dir(&state);
    let root = storage.persistent_path();
    let store = LinkStore::open(root).unwrap();
    pair_hub(&store, &rig.invite(), Some(HUB_LABEL), true).unwrap();
    let id = store.identity().public().node_id().to_string();
    let saved = Session::<Message, Value, Value>::new(MODEL, root.to_str().unwrap());
    let mut db = SessionDatabase::open_state(&storage).unwrap();
    db.save(&saved, None).unwrap();
    let (_stop, _, _ended) = run(store, parts(&storage, root, LinkService::ALL.into(), false));
    rig.until_online(&id, true);

    let mut socket = rig.open_acp_selected(&id, &[(SESSION_FIELD, &saved.id.to_string())]);
    let initialized = rig.exchange(
        &mut socket,
        request(
            1,
            INITIALIZE,
            json!({ "protocolVersion": PROTOCOL_VERSION }),
        ),
    );
    assert!(
        initialized
            .iter()
            .any(|frame| frame.get("result").is_some()),
        "{initialized:?}"
    );
    let refused = rig.exchange(&mut socket, request(2, NEW_SESSION, json!({ "cwd": root })));
    assert_eq!(answer(&refused, 2)["error"]["message"], OTHER_SESSION);
}

#[test]
fn a_socket_that_names_a_session_reaches_its_node_kept_to_that_session() {
    let session = SessionId::generate();
    let probe = Arc::new(Probe::default());
    let showing = Arc::new(Showing::default());
    showing.add(session);
    let linked = Linked::start_with(TestNode::probing_showing(
        Arc::clone(&probe),
        Arc::clone(&showing) as _,
    ));
    let named = session.to_string();

    let _kept = linked
        .rig
        .open_acp_selected(&linked.id, &[(SESSION_FIELD, &named)]);
    eventually(NEVER_HEARD, || probe.acp_sessions().len() == 1);
    let _unscoped = linked.rig.open_acp(&linked.id);
    eventually(NEVER_HEARD, || probe.acp_sessions().len() == 2);
    let instance = linked.node.instance.to_string();
    let other = SessionId::generate().to_string();
    let mut refused = linked.rig.open_acp_selected(
        &linked.id,
        &[(SESSION_FIELD, &other), (INSTANCE_FIELD, &instance)],
    );
    let refusal = linked.rig.close_code(&mut refused);
    let garbled = linked
        .rig
        .acp_refusal(&linked.id, &[(SESSION_FIELD, NOT_AN_ID)]);

    assert_eq!(probe.acp_sessions(), [Some(session), None]);
    assert_eq!(refusal, Some(CloseCode::PolicyDenied.websocket_code()));
    assert_eq!(probe.acp_sessions().len(), 2, "{STILL_TOOK}");
    assert_eq!(
        (garbled.status, garbled.body.as_str()),
        (StatusCode::BAD_REQUEST, NOT_A_SESSION)
    );
}

#[test]
fn a_channel_kept_to_a_session_refuses_another_and_an_unscoped_one_does_not() {
    let session = SessionId::generate();
    let other = SessionId::generate().to_string();
    let linked = Linked::start(Agent::holding(session));
    let mut kept = linked
        .rig
        .open_acp_selected(&linked.id, &[(SESSION_FIELD, &session.to_string())]);
    let mut unscoped = linked.rig.open_acp(&linked.id);
    let initialize = request(
        1,
        INITIALIZE,
        json!({ "protocolVersion": PROTOCOL_VERSION }),
    );
    let load = request(2, LOAD, json!({ "sessionId": other }));
    let new = request(3, NEW_SESSION, json!({ "cwd": "/" }));
    let prompt = request(4, PROMPT, json!({ "sessionId": session.to_string() }));

    let started = linked.rig.exchange(&mut kept, initialize.clone());
    let kept_load = linked.rig.exchange(&mut kept, load.clone());
    let kept_new = linked.rig.exchange(&mut kept, new);
    let kept_prompt = linked.rig.exchange(&mut kept, prompt);
    linked.rig.exchange(&mut unscoped, initialize);
    let unscoped_load = linked.rig.exchange(&mut unscoped, load);

    assert!(answer(&started, 1).get("result").is_some(), "{started:?}");
    for refused in [answer(&kept_load, 2), answer(&kept_new, 3)] {
        assert_eq!(refused["error"]["message"], OTHER_SESSION, "{refused}");
    }
    assert!(
        answer(&kept_prompt, 4).get("result").is_some(),
        "{kept_prompt:?}"
    );
    assert_eq!(answer(&unscoped_load, 2)["error"]["code"], NO_METHOD);
}
