//! `caudra -p` as a user runs it, in a home of its own, answered from a
//! cassette instead of a live model.

#![cfg(unix)]

#[cfg(all(test, caudra_dev_dylib))]
extern crate dev_dylib;

use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::LazyLock;
use std::thread;
use std::time::Duration;

use caudra_agent::StoredSession;
use caudra_agent::peers::NO_HUB;
use caudra_agent::session::hooks::{TOOL_DONE, TOOL_START, TURN_END, TURN_ERROR, TURN_START};
use caudra_config::config_file::{CONFIG_FILE, CONFIG_VERSION, INIT_LUA_FILE};
use caudra_config::files::ENV;
use caudra_config::providers::{PROVIDERS_FILE, PROVIDERS_FORMAT};
use caudra_config::{CODE_TOOL_NAME, PROJECT_DIR};
use caudra_providers::manifest::ManifestRegistry;
use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;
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
    ("XDG_CONFIG_HOME", CONFIG_HOME),
    ("XDG_STATE_HOME", STATE_HOME),
    ("XDG_DATA_HOME", "data"),
    ("XDG_CACHE_HOME", "cache"),
];
const CONFIG_HOME: &str = "config";
const STATE_HOME: &str = "state";
const WORK_DIR: &str = "work";
const CASSETTE: &str = "cassette.json";
const PROVIDER: &str = "anthropic";
/// The lane a request that offers tools is answered from.
const WITH_TOOLS: &str = " with tools";
const UNKNOWN_TOOL: &str = "no_such_tool";
const SESSIONS_SNIPPET: &str = "return await messaging.sessions()";
const CALL_ID: &str = "call-1";
const TOOL_USE: &str = "tool_use";
const END_TURN: &str = "end_turn";
const TEXT: &str = "text";
const JSON: &str = "json";
const STREAM_JSON: &str = "stream-json";
const TYPE: &str = "type";
const USER: &str = "user";
const DONE: &str = "done";
const YOLO: &str = "--yolo";
const PROMPT: &str = "look something up";
const REQUEST_TOKENS: u64 = 100;
const EXIT_TIMEOUT: Duration = Duration::from_secs(60);
const NO_EXIT: &str = "caudra did not exit in time";
const FAILED: i32 = 1;
const SESSION_ID: &str = "session_id";
const IS_ERROR: &str = "is_error";
const LUA_PLUGINS: &str = "lua_plugins";
/// Grants the global init.lua beside it every permission, writes among them.
const PLUGIN_MANIFEST: &str = "plugin.toml";
const HOOK_LOG: &str = "hooks.log";
const USERS_VARIABLE: &str = "FROM_THE_USER";
const PROJECTS_VARIABLE: &str = "FROM_THE_PROJECT";
const SET: &str = "set";
/// What Lua calls a variable that is not set.
const UNSET: &str = "nil";
const ANSWER_SNIPPET: &str = "return 1";
const PLUGIN_CONTEXT_PREFIX: &str = "notes about: ";
const SUMMARY: &str = "## Objective\nLook something up.";
const EARLIER_TEXT: &str = "Looking it up.";
/// More than any model's window, so the next request compacts first.
const FULL_CONTEXT: u64 = 4_000_000;
const RESULT: &str = "result";
const FAILED_TURN_KEEPS_ITS_LENGTH: &str = "a print run that fails records its failure before it stores the turn, so the turn keeps its length";

const CUSTOM_MODEL: &str = "engine/answers";
const CONTENT_LENGTH: &str = "content-length:";
const STRUCTURED_OUTPUT: &str = "structured_output";
const BROKEN_CALL: &str = "the model wrote a tool call that cannot be parsed";
const SCHEMA_NOT_SENT: &str = "every request of the run asks for the schema, tool turns included";

/// A chat model the catalog prices cache reads for, so a compaction repeats the chat request on
/// the tools lane. Found rather than named, so a pin that retires one model picks another.
static MODEL_SPEC: LazyLock<String> = LazyLock::new(|| {
    let entry = ManifestRegistry::get(PROVIDER)
        .and_then(|manifest| {
            manifest
                .listed_models()
                .find(|entry| !entry.small && entry.pricing.cache_read > 0.0)
        })
        .expect("the catalog lists a chat model that reads its cache");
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

fn calling(tool: &str, input: Value) -> Value {
    answer(
        json!([{"type": "tool_use", "id": CALL_ID, "name": tool, "input": input}]),
        TOOL_USE,
    )
}

fn write_cassette(home: &Path, answers: &[Value]) {
    let cassette = json!({"model": *MODEL_SPEC, "answers": answers});
    fs::write(home.join(CASSETTE), cassette.to_string()).expect("cassette");
}

/// A home with a work directory, whose config turns on what `experimental` lists.
fn home_with(experimental: &[&str]) -> TempDir {
    let home = TempDir::new().expect("tempdir");
    fs::create_dir_all(home.path().join(WORK_DIR)).expect("work directory");
    let config = home.path().join(CONFIG_HOME).join(NAMESPACE);
    fs::create_dir_all(&config).expect("config directory");
    let switches: String = experimental
        .iter()
        .map(|switch| format!("{switch} = true\n"))
        .collect();
    fs::write(
        config.join(CONFIG_FILE),
        format!("version = {CONFIG_VERSION}\n[experimental]\n{switches}"),
    )
    .expect("config");
    home
}

/// An OpenAI-compatible server that streams `deltas` in order, one per request, and ends the
/// stream with one that holds an `error`. Joining it gives the request bodies.
fn serve_chat(deltas: Vec<Value>) -> (String, thread::JoinHandle<Vec<Value>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let base = format!("http://{}/v1", listener.local_addr().expect("address"));
    let server = thread::spawn(move || {
        deltas
            .into_iter()
            .map(|delta| {
                let (mut stream, _) = listener.accept().expect("a request");
                let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).expect("a header");
                    let line = line.trim().to_ascii_lowercase();
                    if line.is_empty() {
                        break;
                    }
                    if let Some(value) = line.strip_prefix(CONTENT_LENGTH) {
                        length = value.trim().parse().expect("a length");
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).expect("a body");
                let finish = if delta.get("tool_calls").is_some() {
                    "tool_calls"
                } else {
                    "stop"
                };
                let chunk = if delta.get("error").is_some() {
                    delta
                } else {
                    json!({"choices": [{"index": 0, "delta": delta, "finish_reason": finish}]})
                };
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {chunk}\n\ndata: [DONE]\n\n"
                )
                .expect("an answer");
                serde_json::from_slice(&body).expect("a JSON body")
            })
            .collect()
    });
    (base, server)
}

fn print_run(home: &Path, format: &str, flags: &[&str]) -> Output {
    print_run_on(&MODEL_SPEC, home, format, flags)
}

fn print_run_on(model: &str, home: &Path, format: &str, flags: &[&str]) -> Output {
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
            model,
            "--output-format",
            format,
            "--prompt",
            PROMPT,
        ])
        .args(flags)
        .env(HOME_ENV, home)
        .env(NAMESPACE_ENV, NAMESPACE)
        .current_dir(home.join(WORK_DIR))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let cassette = home.join(CASSETTE);
    if cassette.exists() {
        command.env(PROVIDER_REPLAY_ENV, cassette);
    }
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
    let home = home_with(&[]);
    // The run calls a tool nobody has, asks again, and finds the cassette
    // empty, so it fails after one request completed.
    write_cassette(home.path(), &[calling(UNKNOWN_TOOL, json!({}))]);

    let output = print_run(home.path(), JSON, &[]);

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

/// The model writes text beside its tool call, which is no answer, and one of its calls breaks
/// off, which the server reports in the stream.
#[test]
fn a_print_run_with_tools_asks_for_the_schema_and_prints_the_object() {
    let home = home_with(&[]);
    let schema = json!({
        "type": "object",
        "properties": {"number": {"type": "integer"}},
        "required": ["number"],
        "additionalProperties": false,
    });
    let object = json!({"number": 1});
    let (base, server) = serve_chat(vec![
        json!({"error": {
            "type": "server_error",
            "code": "malformed_tool_call",
            "message": BROKEN_CALL,
        }}),
        json!({"content": EARLIER_TEXT, "tool_calls": [{
            "index": 0,
            "id": CALL_ID,
            "type": "function",
            "function": {
                "name": CODE_TOOL_NAME,
                "arguments": json!({"code": ANSWER_SNIPPET}).to_string(),
            },
        }]}),
        json!({"content": object.to_string()}),
    ]);
    fs::write(
        home.path()
            .join(CONFIG_HOME)
            .join(NAMESPACE)
            .join(PROVIDERS_FILE),
        format!(
            r#"version = {}
[engine]
protocol = "openai"
base_url = "{base}"
api_key = ""
discover_models = false
[[engine.models]]
id = "answers"
"#,
            PROVIDERS_FORMAT.latest
        ),
    )
    .expect("providers");

    let output = print_run_on(
        CUSTOM_MODEL,
        home.path(),
        JSON,
        &[YOLO, "--json-schema", &schema.to_string()],
    );

    let said = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{said}");
    let result: Value = serde_json::from_slice(&output.stdout).expect("a JSON result");
    assert_eq!(result[STRUCTURED_OUTPUT], object);
    for request in server.join().expect("the server answered every request") {
        assert!(request["tools"].is_array(), "{request}");
        assert_eq!(
            request["response_format"]["json_schema"]["schema"], schema,
            "{SCHEMA_NOT_SENT}"
        );
    }
}

/// A print run has no TUI, yet each turn and tool event reaches plugin autocmds once, and a
/// callback may await a write before the process exits.
#[test]
fn a_print_run_fires_each_turn_and_tool_autocmd_once() {
    let home = home_with(&[LUA_PLUGINS]);
    let config = home.path().join(CONFIG_HOME).join(NAMESPACE);
    fs::write(config.join(PLUGIN_MANIFEST), "").expect("plugin manifest");
    let events = [TURN_START, TOOL_START, TOOL_DONE, TURN_END, TURN_ERROR];
    fs::write(
        config.join(INIT_LUA_FILE),
        format!(
            r#"
local heard = {{}}
for _, event in ipairs({{ "{}" }}) do
    caudra.api.create_autocmd(event, {{ callback = function(ev)
        heard[#heard + 1] = ev.event
        local _, err = caudra.fs.write("{HOOK_LOG}", table.concat(heard, "\n"))
        assert(not err, err)
    end }})
end
"#,
            events.join(r#"", ""#)
        ),
    )
    .expect("init.lua");
    write_cassette(
        home.path(),
        &[
            calling(CODE_TOOL_NAME, json!({"code": ANSWER_SNIPPET})),
            answer(json!([{"type": "text", "text": DONE}]), END_TURN),
        ],
    );

    let output = print_run(home.path(), JSON, &[YOLO]);

    let said = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{said}");
    let log = fs::read_to_string(home.path().join(WORK_DIR).join(HOOK_LOG)).expect("hook log");
    assert_eq!(
        log.lines().collect::<Vec<_>>(),
        [TURN_START, TOOL_START, TOOL_DONE, TURN_END],
        "{said}"
    );
}

/// A repository cannot set what Caudra and the user's plugins read from the environment.
#[test]
fn a_print_run_reads_the_users_env_file_and_not_the_projects() {
    let home = home_with(&[LUA_PLUGINS]);
    let config = home.path().join(CONFIG_HOME).join(NAMESPACE);
    let work = home.path().join(WORK_DIR);
    let project = work.join(PROJECT_DIR);
    fs::create_dir(&project).expect("project config directory");
    for (directory, variable) in [(&config, USERS_VARIABLE), (&project, PROJECTS_VARIABLE)] {
        fs::write(directory.join(ENV.name), format!("{variable}={SET}\n")).expect("env file");
    }
    fs::write(config.join(PLUGIN_MANIFEST), "").expect("plugin manifest");
    fs::write(
        config.join(INIT_LUA_FILE),
        format!(
            r#"
caudra.api.create_autocmd("{TURN_START}", {{ callback = function()
    local read = {{}}
    for _, name in ipairs({{ "{USERS_VARIABLE}", "{PROJECTS_VARIABLE}" }}) do
        read[#read + 1] = tostring(caudra.uv.os_getenv(name))
    end
    local _, err = caudra.fs.write("{HOOK_LOG}", table.concat(read, "\n"))
    assert(not err, err)
end }})
"#
        ),
    )
    .expect("init.lua");
    write_cassette(
        home.path(),
        &[answer(json!([{"type": "text", "text": DONE}]), END_TURN)],
    );

    let output = print_run(home.path(), JSON, &[]);

    let said = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{said}");
    let read = fs::read_to_string(work.join(HOOK_LOG)).expect("hook log");
    assert_eq!(read.lines().collect::<Vec<_>>(), [SET, UNSET], "{said}");
}

/// A print run hands its prompt to the plugins' prompt submit hooks, and the context they
/// attach lands in the session after the prompt.
#[test]
fn a_print_run_attaches_plugin_context_after_the_prompt() {
    let home = home_with(&[LUA_PLUGINS]);
    let config = home.path().join(CONFIG_HOME).join(NAMESPACE);
    fs::write(config.join(PLUGIN_MANIFEST), "").expect("plugin manifest");
    fs::write(
        config.join(INIT_LUA_FILE),
        format!(
            r#"caudra.api.register_prompt_submit(function(msg)
    return {{ context = "{PLUGIN_CONTEXT_PREFIX}" .. msg.text }}
end)"#
        ),
    )
    .expect("init.lua");
    write_cassette(
        home.path(),
        &[answer(json!([{"type": "text", "text": DONE}]), END_TURN)],
    );

    let output = print_run(home.path(), JSON, &[]);

    let said = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{said}");
    let result: Value = serde_json::from_slice(&output.stdout).expect("a JSON result");
    let session: SessionId = result[SESSION_ID]
        .as_str()
        .and_then(|id| id.parse().ok())
        .expect("the result names its session");
    let state = StateDir::from_path(home.path().join(STATE_HOME).join(NAMESPACE));
    let stored = StoredSession::load(session, &state).expect("the session is stored");
    let messages = serde_json::to_string(stored.messages()).expect("messages serialize");
    let prompt = messages.find(PROMPT).expect("the prompt is stored");
    let context = messages
        .find(&format!("{PLUGIN_CONTEXT_PREFIX}{PROMPT}"))
        .expect("the plugin context is stored");
    assert!(prompt < context, "{messages}");
}

#[test]
fn a_print_run_with_no_hub_finishes_and_its_messaging_tools_say_so() {
    let home = home_with(&[]);
    write_cassette(
        home.path(),
        &[
            calling(CODE_TOOL_NAME, json!({"code": SESSIONS_SNIPPET})),
            answer(json!([{"type": "text", "text": DONE}]), END_TURN),
        ],
    );

    let output = print_run(home.path(), STREAM_JSON, &[YOLO]);

    let said = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{said}");
    let results: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|event| event[TYPE] == USER)
        .map(|event| event.to_string())
        .collect();
    assert!(
        matches!(results.as_slice(), [result] if result.contains(NO_HUB)),
        "{results:?}"
    );
}

/// The result is the final answer alone: neither the text before a tool call nor the summary a
/// compaction streamed on the way.
#[test_case(TEXT ; "text")]
#[test_case(JSON ; "json")]
fn a_print_run_that_compacts_prints_only_its_final_answer(format: &str) {
    let home = home_with(&[]);
    let mut call = answer(
        json!([
            {"type": "text", "text": EARLIER_TEXT},
            {"type": "tool_use", "id": CALL_ID, "name": CODE_TOOL_NAME, "input": {"code": ANSWER_SNIPPET}},
        ]),
        TOOL_USE,
    );
    call["usage"]["input_tokens"] = json!(FULL_CONTEXT);
    let summary = answer(json!([{"type": "text", "text": SUMMARY}]), END_TURN);
    write_cassette(
        home.path(),
        &[
            call,
            summary,
            answer(json!([{"type": "text", "text": DONE}]), END_TURN),
        ],
    );

    let output = print_run(home.path(), format, &[YOLO]);

    let said = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{said}");
    let printed = if format == JSON {
        serde_json::from_slice::<Value>(&output.stdout).expect("a JSON result")[RESULT].clone()
    } else {
        json!(String::from_utf8_lossy(&output.stdout))
    };
    assert_eq!(printed, DONE, "{said}");
}
