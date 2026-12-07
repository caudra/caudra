//! Hooks and autopilot in sessions the server spawned itself.

use std::sync::Arc;

use caudra_agent::types::Answerer;
use caudra_config::{Feature, FeatureFlags};
use caudra_hooks::spec::HookSpec;
use caudra_storage::sessions::PermissionMode;
use serde_json::{Value, json};
use test_case::test_case;

use super::{Client, Host, REQUEST_PERMISSION, Reply, is_response, isolated, params};
use crate::AcpParams;
use crate::asks::NATIVE_PERMISSION_RESOLVED;
use crate::controls::{AUTOPILOT_CONTROL, HOOK_CONTROL};
use crate::methods::META_FEATURES;
use crate::outbound::CANCEL_REQUEST_METHOD;
use crate::server::CONNECTION_BUDGET_BYTES;
use crate::session::{HOOK_FIRED, HOOK_NOTICE};
use crate::structured::{CAPABILITY, EVENT_METHOD};
use crate::test_support::{CANCELLED, SELECTED_SPEC};
use crate::translate::META_NAMESPACE;

const PROJECT: &str = "project";
const DESCRIPTION: &str = "A test script";
const NOTIFIER: &str = "notifier";
const NOTICE: &str = "Deploy finished";
const PROMPT: &str = "rename foo to bar";
const REPLY: &str = "Renamed.";
const TOOL_ID: &str = "toolu_guarded";
const AUTOPILOT_TOOL_ID: &str = "toolu_autopiloted";
const AUTOPILOT_ALLOW: &str = r#"{"action":"allow","reason":"the user asked for the rename"}"#;
const ALLOW_ONCE: &str = "allow_once";
const REJECT_ONCE: &str = "reject_once";
const END_TURN: &str = "end_turn";
const COMPLETED: &str = "completed";
const HOOK_FEATURE: &str = "hooks";
const AUTOPILOT_FEATURE: &str = "autopilot";
const AUTOPILOT_EVENT: &str = "autopilot";
const ENDED: &str = "ended";
const STOPPED_BY_INTERRUPT: &str = "interrupt";
const PAUSED_BY_USER: &str = "user";
const NO_NOTICE: &str = "the hook's notice must reach the client";
const STILL_ASKED: &str = "the client must still be asked while autopilot decides";
const NOT_ASKED: &str = "an arming that waits on a person must ask the client";

/// `params` whose sessions have hooks switched on.
fn automating(mut params: AcpParams) -> AcpParams {
    automate(&mut params);
    params
}

/// Switches hooks on for the sessions `params` open.
pub(super) fn automate(params: &mut AcpParams) {
    let resolve = Arc::clone(&params.runtime_resolver);
    params.runtime_resolver = Arc::new(move |cwd| {
        let mut runtime = resolve(cwd)?;
        runtime.config.features = FeatureFlags::NONE.with(Feature::Hooks);
        Ok(runtime)
    });
}

pub(super) fn automating_host() -> Host {
    Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
        automating(params(SELECTED_SPEC, models))
    })
}

/// A connection that reads `_caudra/event`s.
fn structured(host: &Host) -> Client {
    host.connect_as(&json!({"_meta": {CAPABILITY: 1}}))
}

fn advertises(opened: &Value, feature: &str) -> bool {
    opened["_meta"][META_NAMESPACE][META_FEATURES]
        .as_array()
        .unwrap()
        .contains(&json!(feature))
}

fn control(client: &mut Client, method: &str, sid: &Value, request: Value) -> i64 {
    client.request(method, json!({"sessionId": sid, "request": request}))
}

/// The `_caudra/event` `frame` carries, when it is of `kind`.
fn event<'a>(frame: &'a Value, kind: &str) -> Option<&'a Value> {
    let event = &frame["params"]["event"];
    (frame["method"] == EVENT_METHOD && event["type"] == kind).then_some(event)
}

/// Every frame up to the response to `id` and the first `found` accepts,
/// whichever of the two arrives last.
fn until_answered_and(client: &Client, id: i64, found: impl Fn(&Value) -> bool) -> Vec<Value> {
    let mut frames = client.until_response(id);
    if !frames.iter().any(&found) {
        frames.extend(client.until(found));
    }
    frames
}

fn response(frames: &[Value], id: i64) -> &Value {
    frames
        .iter()
        .find(|frame| is_response(frame, id))
        .unwrap_or_else(|| panic!("no response to {id} in {frames:#?}"))
}

fn autopilot_ended(frame: &Value) -> Option<&Value> {
    event(frame, AUTOPILOT_EVENT).filter(|event| event["event"] == ENDED)
}

#[test]
fn an_armed_hook_tells_the_client_its_notice_then_its_firing() {
    isolated(|| {
        let spec = HookSpec::source(format!(
            "export const meta = {{ name: \"{NOTIFIER}\", description: \"{DESCRIPTION}\", triggers: [{{ kind: \"armed\" }}] }};\nawait notify(\"{NOTICE}\");\n"
        ));
        let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| AcpParams {
            permission_mode: Some(PermissionMode::Yolo),
            ..automating(params(SELECTED_SPEC, models))
        });
        let mut client = structured(&host);
        let (cwd, script) = client.project(PROJECT);
        let (sid, opened) = client.open(&cwd);
        for feature in [HOOK_FEATURE, AUTOPILOT_FEATURE] {
            assert!(advertises(&opened, feature), "{feature}: {opened:#}");
        }
        script.reply(Reply::Text(REPLY));
        let id = client.prompt(&sid, PROMPT);
        client.until_response(id);

        let arm = control(
            &mut client,
            HOOK_CONTROL,
            &sid,
            json!({"action": "arm", "name": NOTIFIER, "spec": spec.to_json()}),
        );
        let frames = until_answered_and(&client, arm, |frame| event(frame, HOOK_FIRED).is_some());
        host.shutdown();

        let noticed = frames
            .iter()
            .position(|frame| event(frame, HOOK_NOTICE).is_some())
            .expect(NO_NOTICE);
        let fired = frames
            .iter()
            .position(|frame| event(frame, HOOK_FIRED).is_some())
            .unwrap();
        assert!(noticed < fired, "{frames:#?}");
        let notice = &frames[noticed]["params"];
        let firing = &frames[fired]["params"];
        for params in [notice, firing] {
            assert_eq!(params["sessionId"], sid);
            assert_eq!(params["runId"], Value::Null);
        }
        let (notice, firing) = (&notice["event"], &firing["event"]);
        assert_eq!(firing["hook"], NOTIFIER);
        assert_eq!(firing["status"], COMPLETED, "{firing:#}");
        assert_eq!(notice["hook"], NOTIFIER);
        assert_eq!(notice["text"], NOTICE);
        assert_eq!(notice["fire_id"], firing["fire_id"]);
    });
}

/// A client's arming the session's mode leaves to a person asks the client with the whole
/// registration, and arms only once it is allowed.
#[test_case(ALLOW_ONCE, true; "approved")]
#[test_case(REJECT_ONCE, false; "rejected")]
fn a_clients_arming_that_waits_on_a_person_asks_it(answer: &str, approved: bool) {
    isolated(|| {
        let spec = HookSpec::source(format!(
            "export const meta = {{ name: \"{NOTIFIER}\", description: \"{DESCRIPTION}\", triggers: [{{ kind: \"armed\" }}] }};\nawait notify(\"{NOTICE}\");\n"
        ));
        let host = Host::start_with(CONNECTION_BUDGET_BYTES, |models| AcpParams {
            permission_mode: Some(PermissionMode::Ask),
            ..automating(params(SELECTED_SPEC, models))
        });
        let mut client = structured(&host);
        let (cwd, _script) = client.project(PROJECT);
        let (sid, _) = client.open(&cwd);

        let arm = control(
            &mut client,
            HOOK_CONTROL,
            &sid,
            json!({"action": "arm", "name": NOTIFIER, "spec": spec.to_json()}),
        );
        let frames = client.turn(arm, answer);
        host.shutdown();

        let asked = frames
            .iter()
            .find(|frame| frame["method"] == REQUEST_PERMISSION)
            .unwrap_or_else(|| panic!("{NOT_ASKED}: {frames:#?}"));
        let shown = &asked["params"]["toolCall"]["rawInput"];
        assert_eq!(shown["name"], NOTIFIER, "{asked:#}");
        assert!(shown["registration"].is_string(), "{asked:#}");
        let answered = response(&frames, arm);
        assert_eq!(answered["error"].is_null(), approved, "{answered:#}");
    });
}

#[test]
fn an_engaged_autopilot_answers_a_prompt_the_client_answers_otherwise() {
    isolated(|| {
        let host = Host::start();
        let mut client = host.connect();
        let (cwd, script) = client.project(PROJECT);
        let (sid, opened) = client.open(&cwd);
        assert!(advertises(&opened, AUTOPILOT_FEATURE), "{opened:#}");
        assert!(!advertises(&opened, HOOK_FEATURE), "{opened:#}");
        script.reply(Reply::Tool { id: TOOL_ID });
        script.reply(Reply::Text(REPLY));
        let id = client.prompt(&sid, PROMPT);
        let owned = client.turn(id, ALLOW_ONCE);

        let engage = control(
            &mut client,
            AUTOPILOT_CONTROL,
            &sid,
            json!({"action": "engage"}),
        );
        let engaged = client.response(engage);
        script.reply(Reply::Tool {
            id: AUTOPILOT_TOOL_ID,
        });
        script.reply(Reply::Text(AUTOPILOT_ALLOW));
        script.reply(Reply::Text(REPLY));
        let id = client.prompt(&sid, PROMPT);
        let delegated = client.until_response(id);
        host.shutdown();

        assert!(
            owned
                .iter()
                .any(|frame| frame["method"] == REQUEST_PERMISSION)
        );
        assert!(
            owned
                .iter()
                .all(|frame| frame["method"] != NATIVE_PERMISSION_RESOLVED),
            "{owned:#?}"
        );
        assert_eq!(engaged["result"]["engaged"], true, "{engaged:#}");
        let asked = delegated
            .iter()
            .find(|frame| frame["method"] == REQUEST_PERMISSION)
            .expect(STILL_ASKED);
        let resolved = &delegated
            .iter()
            .find(|frame| frame["method"] == NATIVE_PERMISSION_RESOLVED)
            .unwrap_or_else(|| panic!("{delegated:#?}"))["params"];
        assert_eq!(resolved["sessionId"], sid);
        assert_eq!(resolved["by"], json!(Answerer::Autopilot));
        assert!(
            delegated
                .iter()
                .any(|frame| frame["method"] == CANCEL_REQUEST_METHOD
                    && frame["params"]["requestId"] == asked["id"]),
            "{delegated:#?}"
        );
        assert_eq!(response(&delegated, id)["result"]["stopReason"], END_TURN);
    });
}

#[test]
fn a_cancel_ends_autopilot_and_holds_hooks_as_the_users() {
    isolated(|| {
        let host = automating_host();
        let mut client = structured(&host);
        let (cwd, script) = client.project(PROJECT);
        let (sid, _) = client.open(&cwd);
        let engage = control(
            &mut client,
            AUTOPILOT_CONTROL,
            &sid,
            json!({"action": "engage"}),
        );
        client.response(engage);
        script.reply(Reply::Hang);
        let id = client.prompt(&sid, PROMPT);
        script.requested();

        client.cancel(&sid);
        let frames = until_answered_and(&client, id, |frame| autopilot_ended(frame).is_some());
        let pause = control(&mut client, HOOK_CONTROL, &sid, json!({"action": "pause"}));
        let controls = client.response(pause)["result"]["detail"]["controls"].take();
        host.shutdown();

        assert_eq!(response(&frames, id)["result"]["stopReason"], CANCELLED);
        let ended = frames.iter().find_map(autopilot_ended).unwrap();
        assert_eq!(ended["reason"]["by"], STOPPED_BY_INTERRUPT, "{ended:#}");
        assert_eq!(
            controls["pause"]["source"]["kind"], PAUSED_BY_USER,
            "{controls:#}"
        );
    });
}
