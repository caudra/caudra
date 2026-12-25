//! A real session's `computer` calls, made over the server's socket from the process that holds
//! the session, are keyed on that session, while the same claim from any other process is not.

use std::fs;
use std::io;
use std::process::Stdio;
use std::sync::LazyLock;

use caudra_agent::tools::native::computer::wire::{
    AGENT_PATH, AgentCall, AgentReply, AgentRequest, PROTOCOL_VERSION, PointerButton,
};
use caudra_computer::desktop::shots::ShotError;
use caudra_config::CODE_TOOL_NAME;
use caudra_config::spaces::CallerSpace;
use caudra_providers::manifest::ManifestRegistry;
use caudra_serve::RECORD_FILE;
use http::header::{AUTHORIZATION, CONTENT_TYPE};
use http::{Method, Request};
use serde_json::{Value, json};
use wait_timeout::ChildExt;

use super::{BEARER, Browser, EXIT_TIMEOUT, Home, JSON_TYPE, SERVE_ANY_PORT, eventually};

pub(super) const FAKE_COMPUTERS_ENV: &str = "CAUDRA_COMPUTERS_FAKE";
pub(super) const FAKE_ON: &str = "1";
const PROVIDER_REPLAY_ENV: &str = "CAUDRA_PROVIDER_REPLAY";
const HOME_ENV: &str = "HOME";
const CASSETTE: &str = "cassette.json";
const PROVIDER: &str = "anthropic";
const WITH_TOOLS: &str = " with tools";
const CALL_ID: &str = "call-1";
const TOOL_USE: &str = "tool_use";
const END_TURN: &str = "end_turn";
const DONE: &str = "done";
const PROMPT: &str = "click the desktop";
const REQUEST_TOKENS: u64 = 100;
const PRINT_FLAGS: [&str; 3] = ["-p", "--yolo", "--output-format"];
const STREAM_JSON: &str = "stream-json";
const TYPE_FIELD: &str = "type";
const USER_EVENT: &str = "user";
const SESSION_FIELD: &str = "session_id";
const CREATED_BY_FIELD: &str = "created_by";
const NAME_FIELD: &str = "name";
const INSTALLED_FIELD: &str = "installed";
const SECRET_FIELD: &str = "secret";
pub(super) const COMPUTERS_PATH: &str = "/api/n/self/computers";
const RUNTIME_PATH: &str = "/api/n/self/computers/runtime";
const INSTALL_PATH: &str = "/api/n/self/computers/runtime/install";
const SELF_PREFIX: &str = "/api/n/self";
const SESSION_HEADER: &str = "caudra-session";
const BOX: &str = "box";
/// Clicks into its own screenshot, so the run fails unless the server keyed both on one session.
const SNIPPET: &str = r#"const images = await computer.images();
const base = images.find(image => image.id === "desktop-ubuntu");
if (!base || typeof base.local_digest !== "string") throw new Error("missing local image");
if ((await computer.images({ published: true })).length) throw new Error("unexpected template");
const guest = await computer.create("auto", "desktop-ubuntu", {
  kind: "disposable", digest: base.local_digest, minutes: 5, network: "offline",
  cpus: 2, memory_mib: 4096, disk_gib: 16, home_gib: 4
});
const name = String(guest.name);
const current = await computer.get(name);
if (current.id !== guest.id || !(await computer.list()).some(row => row.id === guest.id)) throw new Error("missing disposable");
await computer.remove(name, {stop: true});
await computer.create("box", "desktop-ubuntu");
const shot = await computer.screenshot("box");
await computer.click("box", shot.screenshot_id, 1, 1);
return "proven:" + shot.screenshot_id;"#;
const PROVEN_PREFIX: &str = "proven:";
const ID_END: [char; 2] = ['"', '\\'];
const CLICK_X: u32 = 1;
const CLICK_Y: u32 = 1;
const NOT_INSTALLED: &str = "the fake kernel never installed";
const NO_PROOF: &str = "the session's snippet never clicked into its own screenshot";

static MODEL_SPEC: LazyLock<String> = LazyLock::new(|| {
    let entry = ManifestRegistry::get(PROVIDER)
        .and_then(|manifest| manifest.listed_models().find(|entry| !entry.small))
        .expect("the catalog lists a chat model");
    format!("{PROVIDER}/{}", entry.prefixes[0])
});

fn answer(content: Value, stop_reason: &str) -> Value {
    json!({
        "lane": format!("{}{WITH_TOOLS}", *MODEL_SPEC),
        "message": {"role": "assistant", "content": content},
        "usage": {
            "input_tokens": REQUEST_TOKENS,
            "output_tokens": REQUEST_TOKENS,
            "cache_creation_input_tokens": 0,
            "cache_read_input_tokens": 0,
        },
        "stop_reason": stop_reason,
    })
}

/// `caudra -p` in `home`, answered from a cassette that runs [`SNIPPET`] once.
fn print_session(home: &Home) -> Vec<Value> {
    let cassette = json!({"model": *MODEL_SPEC, "answers": [
        answer(
            json!([{"type": "tool_use", "id": CALL_ID, "name": CODE_TOOL_NAME, "input": {"code": SNIPPET}}]),
            TOOL_USE,
        ),
        answer(json!([{"type": "text", "text": DONE}]), END_TURN),
    ]});
    let cassette_path = home.0.path().join(CASSETTE);
    fs::write(&cassette_path, cassette.to_string()).expect("cassette");
    let mut command = home.caudra(&PRINT_FLAGS);
    command
        .args([STREAM_JSON, "-m", MODEL_SPEC.as_str(), "--prompt", PROMPT])
        .env(HOME_ENV, home.0.path())
        .env(PROVIDER_REPLAY_ENV, &cassette_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("caudra -p starts");
    if child.wait_timeout(EXIT_TIMEOUT).expect("wait").is_none() {
        child.kill().expect("kill caudra -p");
    }
    let output = child.wait_with_output().expect("output");
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{said}");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

/// The server's secret, which any process of the user can read from its record.
fn secret(home: &Home) -> String {
    let record: Value =
        serde_json::from_slice(&fs::read(home.state().join(RECORD_FILE)).expect("record"))
            .expect("record json");
    record[SECRET_FIELD].as_str().expect("a secret").to_owned()
}

/// `request` over TCP with the secret, claiming `session` in the header.
fn claimed(browser: &Browser, secret: &str, session: &str, request: AgentRequest) -> AgentReply {
    let call = AgentCall {
        version: PROTOCOL_VERSION,
        session: None,
        space: CallerSpace::default(),
        user: false,
        computer: None,
        boot: None,
        review: None,
        control: None,
        lease: None,
        node: None,
        apps: None,
        request,
    };
    let request = Request::builder()
        .method(Method::POST)
        .uri(format!("{}{SELF_PREFIX}{AGENT_PATH}", browser.origin))
        .header(AUTHORIZATION, format!("{BEARER}{secret}"))
        .header(SESSION_HEADER, session)
        .header(CONTENT_TYPE, JSON_TYPE)
        .body(serde_json::to_string(&call).expect("call json"))
        .expect("request");
    let mut reply = browser.http.send_blocking(request).expect("reply");
    let text = io::read_to_string(reply.body_mut()).expect("reply text");
    assert!(reply.status().is_success(), "{}: {text}", reply.status());
    serde_json::from_str(&text).expect("an agent reply")
}

/// Installs the kernel that [`FAKE_COMPUTERS_ENV`] fakes on the server of `browser`.
pub(super) fn install_runtime(browser: &Browser) {
    browser.json(Method::POST, INSTALL_PATH, Some(json!({ "consent": true })));
    eventually(NOT_INSTALLED, || {
        browser.json(Method::GET, RUNTIME_PATH, None)[INSTALLED_FIELD] == true
    });
}

#[test]
fn a_print_session_proves_its_computer_calls_and_an_impostor_cannot() {
    let home = Home::in_short_dir();
    let mut serve = home.caudra(&SERVE_ANY_PORT);
    serve.env(FAKE_COMPUTERS_ENV, FAKE_ON);
    let (_server, browser) = home.started(serve, None);
    install_runtime(&browser);

    let events = print_session(&home);

    let session = events
        .iter()
        .find_map(|event| event[SESSION_FIELD].as_str())
        .expect("a session id")
        .to_owned();
    let screenshot = events
        .iter()
        .filter(|event| event[TYPE_FIELD] == USER_EVENT)
        .find_map(|event| {
            let text = event.to_string();
            let (_, rest) = text.split_once(PROVEN_PREFIX)?;
            rest.split(ID_END).next().map(str::to_owned)
        })
        .unwrap_or_else(|| panic!("{NO_PROOF}: {events:?}"));
    let listed = browser.json(Method::GET, COMPUTERS_PATH, None);
    let made = listed
        .as_array()
        .expect("a list")
        .iter()
        .find(|computer| computer[NAME_FIELD] == BOX)
        .expect("the session's computer");
    assert_eq!(made[CREATED_BY_FIELD], session.as_str());

    let impostor = claimed(
        &browser,
        &secret(&home),
        &session,
        AgentRequest::Click {
            name: BOX.to_owned(),
            x: CLICK_X,
            y: CLICK_Y,
            screenshot_id: screenshot.clone(),
            button: PointerButton::Left,
            screenshot: false,
        },
    );
    assert_eq!(
        Result::from(impostor),
        Err(ShotError::Unknown(screenshot).to_string())
    );
}
