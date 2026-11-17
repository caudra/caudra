//! `caudra -p` as a user runs it, in a home of its own, answered from a
//! cassette instead of a live model.

#![cfg(unix)]

use std::env;
use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use caudra_agent::StoredSession;
use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use serde_json::{Value, json};
use tempfile::TempDir;
use wait_timeout::ChildExt;

const BINARY: &str = env!("CARGO_BIN_EXE_caudra");
const CAUDRA_ENV_PREFIX: &str = "CAUDRA_";
const NAMESPACE_ENV: &str = "CAUDRA_NAMESPACE";
const NAMESPACE: &str = "caudra-print-it";
const PROVIDER_REPLAY_ENV: &str = "CAUDRA_PROVIDER_REPLAY";
const HOME_ENV: &str = "HOME";
const PROXY_ENV: [&str; 8] = [
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
    "NO_PROXY",
    "no_proxy",
];
const XDG_HOMES: [(&str, &str); 4] = [
    ("XDG_CONFIG_HOME", "config"),
    ("XDG_STATE_HOME", STATE_HOME),
    ("XDG_DATA_HOME", "data"),
    ("XDG_CACHE_HOME", "cache"),
];
const STATE_HOME: &str = "state";
const WORK_DIR: &str = "work";
const CASSETTE: &str = "cassette.json";
const MODEL_SPEC: &str = "anthropic/claude-sonnet-4-5";
/// The lane a request that offers tools is answered from.
const WITH_TOOLS: &str = " with tools";
const UNKNOWN_TOOL: &str = "no_such_tool";
const PROMPT: &str = "look something up";
const REQUEST_TOKENS: u64 = 100;
const EXIT_TIMEOUT: Duration = Duration::from_secs(60);
const NO_EXIT: &str = "caudra did not exit in time";
const FAILED: i32 = 1;
const SESSION_ID: &str = "session_id";
const IS_ERROR: &str = "is_error";
const FAILED_TURN_KEEPS_ITS_LENGTH: &str = "a print run that fails records its failure before it stores the turn, so the turn keeps its length";

/// One answered request that calls a tool nobody has, so the run asks
/// again and the cassette has no answer left: the run fails after a request
/// completed.
fn one_answer_then_none(path: &Path) {
    let cassette = json!({
        "model": MODEL_SPEC,
        "answers": [{
            "lane": format!("{MODEL_SPEC}{WITH_TOOLS}"),
            "message": {
                "role": "assistant",
                "content": [{"type": "tool_use", "id": "call-1", "name": UNKNOWN_TOOL, "input": {}}],
            },
            "usage": {
                "input_tokens": REQUEST_TOKENS,
                "output_tokens": REQUEST_TOKENS,
                "cache_creation_input_tokens": 0,
                "cache_read_input_tokens": 0,
            },
            "stop_reason": "tool_use",
        }],
    });
    fs::write(path, cassette.to_string()).expect("cassette");
}

fn print_run(home: &Path) -> Output {
    let mut command = Command::new(BINARY);
    for (variable, _) in env::vars_os() {
        if variable
            .to_str()
            .is_some_and(|name| name.starts_with(CAUDRA_ENV_PREFIX))
        {
            command.env_remove(variable);
        }
    }
    for variable in PROXY_ENV {
        command.env_remove(variable);
    }
    command
        .args([
            "-p",
            "-m",
            MODEL_SPEC,
            "--output-format",
            "json",
            "--prompt",
            PROMPT,
        ])
        .env(HOME_ENV, home)
        .env(NAMESPACE_ENV, NAMESPACE)
        .env(PROVIDER_REPLAY_ENV, home.join(CASSETTE))
        .current_dir(home.join(WORK_DIR))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (variable, dir) in XDG_HOMES {
        command.env(variable, home.join(dir));
    }
    let mut child = command.spawn().expect("caudra starts");
    if child
        .wait_timeout(EXIT_TIMEOUT)
        .expect("wait for caudra")
        .is_none()
    {
        child.kill().expect("kill caudra");
        panic!("{NO_EXIT}");
    }
    child.wait_with_output().expect("output")
}

#[test]
fn a_failed_print_run_stores_how_long_its_turn_took() {
    let home = TempDir::new().expect("tempdir");
    fs::create_dir_all(home.path().join(WORK_DIR)).expect("work directory");
    one_answer_then_none(&home.path().join(CASSETTE));

    let output = print_run(home.path());

    let said = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(FAILED), "{said}");
    let result: Value = serde_json::from_slice(&output.stdout).expect("a JSON result");
    assert_eq!(result[IS_ERROR], true, "{result}");
    let session: SessionId = result[SESSION_ID]
        .as_str()
        .and_then(|id| id.parse().ok())
        .expect("the result names its session");
    let state = StateDir::from_path(home.path().join(STATE_HOME).join(NAMESPACE));
    let stored = StoredSession::load(session, &state).expect("the session is stored");
    let turns: Vec<_> = stored.turn_totals().values().collect();
    assert!(
        matches!(turns.as_slice(), [turn]
            if turn.input_tokens == REQUEST_TOKENS && turn.duration_ms.is_some()),
        "{FAILED_TURN_KEEPS_ITS_LENGTH}: {turns:?}"
    );
}
