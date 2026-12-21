//! The mode a `session/new` opens in: the one its client named, else `ui.default_mode` for a
//! client that announced `caudra/defaultMode`, else Build.

use std::fs;
use std::path::Path;

use caudra_config::config_file::project_config_path;
use serde_json::{Value, json};
use test_case::test_case;

use super::methods::SESSION_NEW;
use super::{Client, Host, isolated};
use crate::asks::CLIENT_DEFAULT_MODE;
use crate::dispatch::SESSION_DEFAULTS;
use crate::lifecycle::{META_MODE, MODE_NOT_KNOWN};
use crate::listing::RELATIVE_CWD;
use crate::methods::{MODE_BUILD, MODE_CONFIG_ID, MODE_PLAN};
use crate::translate::META_NAMESPACE;

const PROJECT: &str = "starting";
const RELATIVE: &str = "relative/project";
const UNKNOWN_MODE: &str = "review";

fn capabilities(follows_default: bool) -> Value {
    json!({"_meta": {CLIENT_DEFAULT_MODE: follows_default}})
}

/// Sets the project's `ui.default_mode`.
fn configure(cwd: &Path, mode: &str) {
    let config = project_config_path(cwd);
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, format!("[ui]\ndefault_mode = \"{mode}\"\n")).unwrap();
}

fn start(client: &mut Client, cwd: &Path, mode: Option<&str>) -> Value {
    let mut params = json!({"cwd": cwd, "mcpServers": []});
    if let Some(mode) = mode {
        params["_meta"] = json!({META_NAMESPACE: {META_MODE: mode}});
    }
    let id = client.request(SESSION_NEW, params);
    client.response(id)
}

fn current_mode(started: &Value) -> (&Value, &Value) {
    let result = &started["result"];
    let option = result["configOptions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|option| option["id"] == MODE_CONFIG_ID)
        .unwrap();
    (&result["modes"]["currentModeId"], &option["currentValue"])
}

/// The response already says the mode the session opened in, in its modes and its options.
#[test_case(false, None, None, MODE_BUILD; "another_editor_starts_in_build")]
#[test_case(true, None, None, MODE_PLAN; "a_caudra_client_follows_the_default")]
#[test_case(true, Some(MODE_BUILD), None, MODE_BUILD; "the_projects_default")]
#[test_case(true, None, Some(MODE_BUILD), MODE_BUILD; "named_build")]
#[test_case(false, None, Some(MODE_PLAN), MODE_PLAN; "named_plan")]
fn a_new_session_opens_in_the_mode_named_else_the_default(
    follows_default: bool,
    configured: Option<&str>,
    named: Option<&str>,
    expected: &str,
) {
    isolated(|| {
        let host = Host::start();
        let mut client = host.connect_as(&capabilities(follows_default));
        let (cwd, _script) = client.project(PROJECT);
        if let Some(mode) = configured {
            configure(&cwd, mode);
        }
        let started = start(&mut client, &cwd, named);
        assert_eq!(
            current_mode(&started),
            (&json!(expected), &json!(expected)),
            "{started}"
        );
    });
}

#[test]
fn a_new_session_naming_an_unknown_mode_is_refused() {
    isolated(|| {
        let host = Host::start();
        let mut client = host.connect();
        let (cwd, _script) = client.project(PROJECT);
        let refused = start(&mut client, &cwd, Some(UNKNOWN_MODE));
        assert_eq!(refused["error"]["data"], MODE_NOT_KNOWN, "{refused}");
    });
}

/// The default a client is shown before it starts a session is the one that session opens in.
#[test_case(false, None, MODE_BUILD; "another_editor")]
#[test_case(true, None, MODE_PLAN; "a_caudra_client")]
#[test_case(true, Some(MODE_BUILD), MODE_BUILD; "the_projects_default")]
fn the_session_defaults_name_the_mode_a_new_session_opens_in(
    follows_default: bool,
    configured: Option<&str>,
    expected: &str,
) {
    isolated(|| {
        let host = Host::start();
        let mut client = host.connect_as(&capabilities(follows_default));
        let (cwd, _script) = client.project(PROJECT);
        if let Some(mode) = configured {
            configure(&cwd, mode);
        }
        let id = client.request(SESSION_DEFAULTS, json!({"cwd": cwd}));
        assert_eq!(client.response(id)["result"][META_MODE], expected);
        let started = start(&mut client, &cwd, None);
        assert_eq!(current_mode(&started).0, expected, "{started}");
    });
}

#[test]
fn the_session_defaults_of_a_relative_directory_are_refused() {
    isolated(|| {
        let host = Host::start();
        let mut client = host.connect_as(&capabilities(true));
        let id = client.request(SESSION_DEFAULTS, json!({"cwd": RELATIVE}));
        let refused = client.response(id);
        assert!(
            refused["error"].to_string().contains(RELATIVE_CWD),
            "{refused}"
        );
    });
}
