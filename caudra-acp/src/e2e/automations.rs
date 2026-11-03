//! Workflows, automations and autopilot in sessions the server spawned itself.

use std::fs;
use std::sync::Arc;

use caudra_agent::types::Answerer;
use caudra_config::{Feature, FeatureFlags};
use caudra_storage::paths::config_dir;
use serde_json::{Value, json};

use super::{Client, Host, REQUEST_PERMISSION, Reply, is_response, isolated, params};
use crate::AcpParams;
use crate::asks::NATIVE_PERMISSION_RESOLVED;
use crate::controls::{AUTOMATION_CONTROL, AUTOPILOT_CONTROL, WORKFLOW_CONTROL};
use crate::methods::META_FEATURES;
use crate::outbound::CANCEL_REQUEST_METHOD;
use crate::server::CONNECTION_BUDGET_BYTES;
use crate::session::{AUTOMATION_FIRED, AUTOMATION_NOTICE};
use crate::structured::{CAPABILITY, EVENT_METHOD};
use crate::test_support::{CANCELLED, SELECTED_SPEC};
use crate::translate::META_NAMESPACE;

const PROJECT: &str = "project";
const WORKFLOWS_SUBDIR: &str = "workflows";
const AUTOMATIONS_SUBDIR: &str = "automations";
const SCRIPT_EXTENSION: &str = "ts";
const DESCRIPTION: &str = "A test script";
const WORKFLOW: &str = "echo";
const REPORT: &str = "nothing to rename";
const NOTIFIER: &str = "notifier";
const NOTICE: &str = "Deploy finished";
const PROMPT: &str = "rename foo to bar";
const REPLY: &str = "Renamed.";
const TOOL_ID: &str = "toolu_guarded";
const AUTOPILOT_TOOL_ID: &str = "toolu_autopiloted";
const AUTOPILOT_ALLOW: &str = r#"{"action":"allow","reason":"the user asked for the rename"}"#;
const ALLOW_ONCE: &str = "allow_once";
const END_TURN: &str = "end_turn";
const COMPLETED: &str = "completed";
const WORKFLOW_FEATURE: &str = "workflow";
const AUTOMATION_FEATURE: &str = "automation";
const AUTOPILOT_FEATURE: &str = "autopilot";
const WORKFLOW_EVENT: &str = "workflow";
const SNAPSHOT: &str = "snapshot";
const STARTED: &str = "started";
const AUTOPILOT_EVENT: &str = "autopilot";
const ENDED: &str = "ended";
const STOPPED_BY_INTERRUPT: &str = "interrupt";
const PAUSED_BY_USER: &str = "user";
const UNREPORTED: &str = "the next prompt must carry the finished run's report to the model";
const NO_NOTICE: &str = "the automation's notice must reach the client";
const STILL_ASKED: &str = "the client must still be asked while autopilot decides";

/// `params` whose sessions have workflows and automations switched on.
fn automating(mut params: AcpParams) -> AcpParams {
    let resolve = Arc::clone(&params.runtime_resolver);
    params.runtime_resolver = Arc::new(move |cwd, stored| {
        let mut runtime = resolve(cwd, stored)?;
        runtime.config.features = FeatureFlags::NONE
            .with(Feature::Workflows)
            .with(Feature::Automations);
        Ok(runtime)
    });
    params
}

fn automating_host() -> Host {
    Host::start_with(CONNECTION_BUDGET_BYTES, |models| {
        automating(params(SELECTED_SPEC, models))
    })
}

/// A connection that reads `_caudra/event`s.
fn structured(host: &Host) -> Client {
    host.connect_as(&json!({"_meta": {CAPABILITY: 1}}))
}

/// Writes `source` as the user script `name`, which runs without being trusted first.
fn user_script(subdir: &str, name: &str, source: &str) {
    let dir = config_dir().unwrap().join(subdir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(format!("{name}.{SCRIPT_EXTENSION}")), source).unwrap();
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

fn workflow_completed(frame: &Value) -> bool {
    event(frame, WORKFLOW_EVENT).is_some_and(|event| {
        event["kind"] == SNAPSHOT
            && event["workflow_name"] == WORKFLOW
            && event["status"] == COMPLETED
    })
}

fn autopilot_ended(frame: &Value) -> Option<&Value> {
    event(frame, AUTOPILOT_EVENT).filter(|event| event["event"] == ENDED)
}

/// A client's ack holds no receipt of the report, so the session keeps it
/// pending and hands it to the model with the next prompt.
#[test]
fn a_spawned_session_runs_a_workflow_and_reports_it_with_the_next_prompt() {
    isolated(|| {
        user_script(
            WORKFLOWS_SUBDIR,
            WORKFLOW,
            &format!(
                "export const meta = {{ name: \"{WORKFLOW}\", description: \"{DESCRIPTION}\" }};\nreturn {{ report: \"{REPORT}\" }};\n"
            ),
        );
        let host = automating_host();
        let mut client = structured(&host);
        let (cwd, script) = client.project(PROJECT);
        let (sid, opened) = client.open(&cwd);
        for feature in [WORKFLOW_FEATURE, AUTOMATION_FEATURE, AUTOPILOT_FEATURE] {
            assert!(advertises(&opened, feature), "{feature}: {opened:#}");
        }

        let start = control(
            &mut client,
            WORKFLOW_CONTROL,
            &sid,
            json!({"action": "start", "name": WORKFLOW}),
        );
        let frames = until_answered_and(&client, start, workflow_completed);
        let started = &response(&frames, start)["result"];
        let done = frames
            .iter()
            .find(|frame| workflow_completed(frame))
            .map(|frame| &frame["params"]["event"])
            .unwrap();
        let ack = control(
            &mut client,
            WORKFLOW_CONTROL,
            &sid,
            json!({"action": "ack", "runId": done["run_id"], "revision": done["revision"]}),
        );
        let acked = client.response(ack);
        script.reply(Reply::Text(REPLY));
        let id = client.prompt(&sid, PROMPT);
        client.until_response(id);
        let reported = script.last_sent();
        host.shutdown();

        assert_eq!(started["kind"], STARTED, "{started:#}");
        assert_eq!(done["run_id"], started["detail"]["run_id"]);
        assert_eq!(done["result"]["report"], REPORT);
        assert_eq!(done["outbox_pending"], true, "{done:#}");
        assert_eq!(acked["result"], json!({"kind": "acked", "detail": false}));
        assert!(
            reported.iter().any(|message| message
                .first_text_content()
                .is_some_and(|text| text.contains(REPORT))),
            "{UNREPORTED}"
        );
    });
}

#[test]
fn an_armed_automation_tells_the_client_its_notice_then_its_firing() {
    isolated(|| {
        user_script(
            AUTOMATIONS_SUBDIR,
            NOTIFIER,
            &format!(
                "export const meta = {{ name: \"{NOTIFIER}\", description: \"{DESCRIPTION}\", triggers: [{{ kind: \"armed\" }}] }};\nawait notify(\"{NOTICE}\");\n"
            ),
        );
        let host = automating_host();
        let mut client = structured(&host);
        let (cwd, script) = client.project(PROJECT);
        let (sid, _) = client.open(&cwd);
        script.reply(Reply::Text(REPLY));
        let id = client.prompt(&sid, PROMPT);
        client.until_response(id);

        let arm = control(
            &mut client,
            AUTOMATION_CONTROL,
            &sid,
            json!({"action": "arm", "name": NOTIFIER}),
        );
        let frames = until_answered_and(&client, arm, |frame| {
            event(frame, AUTOMATION_FIRED).is_some()
        });
        host.shutdown();

        let noticed = frames
            .iter()
            .position(|frame| event(frame, AUTOMATION_NOTICE).is_some())
            .expect(NO_NOTICE);
        let fired = frames
            .iter()
            .position(|frame| event(frame, AUTOMATION_FIRED).is_some())
            .unwrap();
        assert!(noticed < fired, "{frames:#?}");
        let notice = &frames[noticed]["params"];
        let firing = &frames[fired]["params"];
        for params in [notice, firing] {
            assert_eq!(params["sessionId"], sid);
            assert_eq!(params["runId"], Value::Null);
        }
        let (notice, firing) = (&notice["event"], &firing["event"]);
        assert_eq!(firing["automation"], NOTIFIER);
        assert_eq!(firing["status"], COMPLETED, "{firing:#}");
        assert_eq!(notice["automation"], NOTIFIER);
        assert_eq!(notice["text"], NOTICE);
        assert_eq!(notice["fire_id"], firing["fire_id"]);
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
        for feature in [WORKFLOW_FEATURE, AUTOMATION_FEATURE] {
            assert!(!advertises(&opened, feature), "{feature}: {opened:#}");
        }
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
        // Autopilot reads the conversation only once an engaged turn ends or
        // runs a call, and escalates a prompt asked before that.
        script.reply(Reply::Text(REPLY));
        let read = client.prompt(&sid, PROMPT);
        client.until_response(read);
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
fn a_cancel_ends_autopilot_and_holds_automations_as_the_users() {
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
        let pause = control(
            &mut client,
            AUTOMATION_CONTROL,
            &sid,
            json!({"action": "pause"}),
        );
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
