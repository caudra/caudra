//! A plugin tool call in a session whose directory is not the process's, as in
//! `caudra serve` or `caudra acp`, acts on the session's files and asks about
//! the same path it acts on. Plugin code outside a call acts in the directory
//! of the session its host serves, or in the process's when it serves none. An
//! event, command or keymap of one session acts in that session's directory.

#[cfg(all(test, caudra_dev_dylib))]
extern crate dev_dylib;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use caudra_agent::agent::tool_dispatch::{self, Emit};
use caudra_agent::permissions::{PermissionAnswer, PermissionManager, PermissionRequest};
use caudra_agent::session::hooks::{SessionHooks, TURN_END};
use caudra_agent::tools::test_support::{stub_ctx, stub_ctx_asking};
use caudra_agent::tools::{ToolContext, ToolRegistry};
use caudra_agent::{AgentEvent, AgentMode, Envelope, EventSender};
use caudra_config::PermissionsConfig;
use caudra_lua::{PluginHost, UiAction};
use serde_json::json;
use tempfile::TempDir;
use test_case::test_case;

const PLUGIN: &str = "session_dir";
const TOOL: &str = "session_dir_probe";
const FILE: &str = "session-dir-probe.txt";
const CONTENT: &str = "written by the plugin";
const CALL_ID: &str = "session-dir-1";
const UNANSWERED: &str = "the call asked more permission questions than expected";
const STRAY_WRITE: &str = "the plugin wrote into the process directory";
const PROBE: &str = "session_dir_resolved";
const EVENT: &str = "SessionStatusChanged";
const OUTSIDE_PROCESS_DIR: &str = "the session must run outside the process directory";
const COMMAND: &str = "/where";
const NO_ACTION: &str = "the handler never reported its directory";
const ACTION_DEADLINE: Duration = Duration::from_secs(5);
const UNSETTLED: &str = "the event callbacks never finished";

fn plugin(writer: &str) -> String {
    format!(
        r#"
caudra.api.register_tool({{
    name = "{TOOL}",
    description = "writes a file, then reads it back",
    schema = {{
        type = "object",
        properties = {{ path = {{ type = "string" }} }},
        required = {{ "path" }},
    }},
    mutable_path = "path",
    permission_scopes = function(input)
        return {{ scopes = {{ caudra.fs.abspath(input.path) }} }}
    end,
    handler = function(input)
        local _, err = {writer}
        if err then return {{ llm_output = err, is_error = true }} end
        local text, read_err = caudra.fs.read(input.path)
        return text or read_err
    end,
}})
"#
    )
}

struct Session {
    _dir: TempDir,
    registry: Arc<ToolRegistry>,
    _host: PluginHost,
    permissions: Arc<PermissionManager>,
    events: flume::Receiver<Envelope>,
    ctx: ToolContext,
}

impl Session {
    fn with_plugin(source: &str) -> Self {
        let dir = TempDir::new().unwrap();
        let registry = Arc::new(ToolRegistry::new());
        let host = PluginHost::new(Arc::clone(&registry)).unwrap();
        host.load_source(PLUGIN, source).unwrap();
        let permissions = Arc::new(PermissionManager::new_nonpersistent(
            PermissionsConfig::default(),
            dir.path().to_path_buf(),
            Arc::default(),
        ));
        let (tx, events) = flume::unbounded();
        let ctx = stub_ctx_asking(
            &AgentMode::Build,
            Arc::clone(&permissions),
            &EventSender::new(tx, 0),
        );
        assert_ne!(
            Some(ctx.permissions.project_cwd()),
            std::env::current_dir().ok(),
            "{OUTSIDE_PROCESS_DIR}"
        );
        Self {
            _dir: dir,
            registry,
            _host: host,
            permissions,
            events,
            ctx,
        }
    }

    fn file(&self) -> PathBuf {
        self.ctx.permissions.project_cwd().join(FILE)
    }

    /// Runs the tool on `FILE`, allowing each permission question once, and
    /// returns its output with what it asked.
    fn call(&self) -> (String, Vec<PermissionRequest>) {
        let input = json!({ "path": FILE });
        let mut asked = Vec::new();
        let run = tool_dispatch::run(
            &self.registry,
            None,
            CALL_ID.into(),
            TOOL,
            &input,
            &self.ctx,
            Emit::Silent,
        );
        let answering = async {
            loop {
                let envelope = self.events.recv_async().await.expect("events stay open");
                if let AgentEvent::PermissionRequest(request) = envelope.event {
                    assert!(asked.is_empty(), "{UNANSWERED}");
                    assert!(
                        self.permissions
                            .answer(&request.id, PermissionAnswer::AllowOnce)
                    );
                    asked.push(*request);
                }
            }
        };
        let done = smol::block_on(smol::future::or(run, answering));
        (done.output.as_text().to_string(), asked)
    }
}

#[test_case(&format!(r#"caudra.fs.write(input.path, "{CONTENT}")"#) ; "relative_fs_write")]
#[test_case(
    &format!(r#"caudra.fs.write(caudra.fs.joinpath(caudra.uv.cwd(), input.path), "{CONTENT}")"#)
    ; "write_under_uv_cwd"
)]
fn a_plugin_call_writes_where_its_permission_check_points(writer: &str) {
    let session = Session::with_plugin(&plugin(writer));

    let (output, asked) = session.call();

    assert_eq!(output, CONTENT);
    assert_eq!(fs::read_to_string(session.file()).unwrap(), CONTENT);
    assert!(!Path::new(FILE).exists(), "{STRAY_WRITE}");
    let [request] = asked.as_slice() else {
        panic!("{UNANSWERED}: {asked:?}");
    };
    assert_eq!(
        request.scopes,
        [session.file().to_string_lossy().into_owned()]
    );
}

#[test_case(&format!(r#"caudra.fs.glob("{FILE}")[1]"#) ; "glob")]
#[test_case(&format!(r#"caudra.fs.grep("{CONTENT}")[1].path"#) ; "grep")]
fn a_plugin_search_starts_in_the_session_directory(search: &str) {
    let session = Session::with_plugin(&format!(
        r#"
caudra.api.register_tool({{
    name = "{TOOL}",
    description = "writes a file, then finds it",
    schema = {{ type = "object", properties = {{ path = {{ type = "string" }} }} }},
    handler = function()
        caudra.fs.write("{FILE}", "{CONTENT}")
        return {search}
    end,
}})
"#
    ));

    let (output, _) = session.call();

    assert_eq!(Path::new(&output), session.file());
}

#[test]
fn a_plugin_write_locks_the_session_file() {
    let session = Session::with_plugin(&plugin("nil, nil"));
    let invocation = session
        .registry
        .get(TOOL)
        .unwrap()
        .tool
        .parse(&json!({ "path": FILE }))
        .unwrap();

    assert_eq!(invocation.mutation_targets(&session.ctx), [session.file()]);
}

#[cfg(unix)]
#[test]
fn a_plugin_job_starts_in_the_session_directory() {
    let session = Session::with_plugin(&format!(
        r#"
caudra.api.register_tool({{
    name = "{TOOL}",
    description = "prints the directory a job starts in",
    schema = {{ type = "object", properties = {{ path = {{ type = "string" }} }} }},
    handler = function()
        return caudra.fn.jobwait(caudra.fn.jobstart("pwd -P")).stdout
    end,
}})
"#
    ));

    let (output, _) = session.call();

    assert_eq!(
        Path::new(output.trim()),
        session.ctx.permissions.project_cwd()
    );
}

/// A plugin whose `record` resolves `FILE` when `trigger` runs it, and whose
/// probe tool returns what it resolved.
fn recorder(trigger: &str) -> String {
    format!(
        r#"
local resolved = "never recorded"
local function record()
    resolved = caudra.fs.abspath("{FILE}")
end
{trigger}
caudra.api.register_tool({{
    name = "{PROBE}",
    description = "returns where record resolved the file",
    schema = {{ type = "object", properties = {{}} }},
    handler = function() return resolved end,
}})
"#
    )
}

/// Requests run in order, so the probe sees every event sent before it.
fn probe(registry: &ToolRegistry) -> PathBuf {
    let invocation = registry.get(PROBE).unwrap().tool.parse(&json!({})).unwrap();
    let result = smol::block_on(invocation.execute(&stub_ctx(&AgentMode::Build)));
    PathBuf::from(result.output.unwrap().as_text().to_string())
}

fn session_host(session: &TempDir) -> (Arc<ToolRegistry>, PluginHost) {
    assert_ne!(
        Some(session.path().to_path_buf()),
        std::env::current_dir().ok(),
        "{OUTSIDE_PROCESS_DIR}"
    );
    let registry = Arc::new(ToolRegistry::new());
    let host = PluginHost::for_session(
        Arc::clone(&registry),
        Some(session.path().to_path_buf()),
        true,
    )
    .unwrap();
    (registry, host)
}

#[test_case("record()", false ; "at_load")]
#[test_case(
    &format!(r#"caudra.api.create_autocmd("{EVENT}", {{ callback = record }})"#),
    true
    ; "in_an_autocmd"
)]
fn plugin_code_outside_a_call_resolves_paths_in_its_hosts_session(trigger: &str, fire: bool) {
    let session = TempDir::new().unwrap();
    let (registry, host) = session_host(&session);
    host.load_source(PLUGIN, &recorder(trigger)).unwrap();

    if fire {
        let events = host.event_handle();
        events.fire_autocmd(EVENT, json!({}));
        assert!(events.settle_autocmds(ACTION_DEADLINE), "{UNSETTLED}");
    }

    assert_eq!(probe(&registry), session.path().join(FILE));
}

/// A session's turn events reach plugins wherever it runs, and their callbacks may await, as
/// a write does.
#[test]
fn an_event_callback_writes_into_the_session_it_is_about() {
    let session = TempDir::new().unwrap();
    let host = PluginHost::new(Arc::new(ToolRegistry::new())).unwrap();
    host.load_source(
        PLUGIN,
        &format!(
            r#"caudra.api.create_autocmd("{TURN_END}", {{ callback = function()
    local _, err = caudra.fs.write("{FILE}", "{CONTENT}")
    assert(not err, err)
end }})"#
        ),
    )
    .unwrap();

    let events = host.event_handle();
    events.fire(TURN_END, json!({}), Some(session.path().to_path_buf()));

    assert!(events.settle_autocmds(ACTION_DEADLINE), "{UNSETTLED}");
    assert_eq!(
        fs::read_to_string(session.path().join(FILE)).unwrap(),
        CONTENT
    );
    assert!(!Path::new(FILE).exists(), "{STRAY_WRITE}");
}

#[test]
fn a_plugin_load_writes_into_its_hosts_session() {
    let session = TempDir::new().unwrap();
    let (_registry, host) = session_host(&session);

    host.load_source(
        PLUGIN,
        &format!(r#"caudra.fs.write("{FILE}", "{CONTENT}")"#),
    )
    .unwrap();

    assert_eq!(
        fs::read_to_string(session.path().join(FILE)).unwrap(),
        CONTENT
    );
    assert!(!Path::new(FILE).exists(), "{STRAY_WRITE}");
}

/// One host serves every tab of a TUI, so an event about a session resolves paths in that
/// session's directory, and a global UI event in the process's.
#[test_case(true ; "session_event")]
#[test_case(false ; "global_event")]
fn an_event_resolves_paths_in_the_session_it_is_about(about_a_session: bool) {
    let session = TempDir::new().unwrap();
    let registry = Arc::new(ToolRegistry::new());
    let host = PluginHost::new(Arc::clone(&registry)).unwrap();
    host.load_source(
        PLUGIN,
        &recorder(&format!(
            r#"caudra.api.create_autocmd("{EVENT}", {{ callback = record }})"#
        )),
    )
    .unwrap();

    let events = host.event_handle();
    if about_a_session {
        events.fire_session_autocmd(EVENT, json!({}), Some(session.path().to_path_buf()));
    } else {
        events.fire_autocmd(EVENT, json!({}));
    }
    assert!(events.settle_autocmds(ACTION_DEADLINE), "{UNSETTLED}");

    let expected = if about_a_session {
        session.path().to_path_buf()
    } else {
        std::env::current_dir().unwrap()
    };
    assert_eq!(probe(&registry), expected.join(FILE));
}

/// A command and a keymap run for the tab they were used in, so `caudra.uv.cwd()` is that
/// tab's directory.
#[test_case(true ; "command")]
#[test_case(false ; "keymap")]
fn a_command_or_keymap_sees_its_sessions_directory(command: bool) {
    let session = TempDir::new().unwrap();
    let host = PluginHost::new(Arc::new(ToolRegistry::new())).unwrap();
    host.load_source(
        PLUGIN,
        &format!(
            r#"
local function report() caudra.ui.flash(caudra.uv.cwd()) end
caudra.api.register_command({{ name = "{COMMAND}", handler = report }})
caudra.keymap.set("n", "<C-g>", report, {{ desc = "report the directory" }})
"#
        ),
    )
    .unwrap();
    let actions = host.ui_action_rx();
    let dir = Some(session.path().to_path_buf());

    if command {
        host.event_handle().run_command(
            Arc::from(PLUGIN),
            Arc::from(COMMAND),
            String::new(),
            0,
            dir,
        );
    } else {
        let id = host.keymap_reader().load().entries[0].id;
        assert!(host.event_handle().run_keybind_callback(id, dir));
    }

    let UiAction::Flash(cwd) = actions.recv_timeout(ACTION_DEADLINE).expect(NO_ACTION) else {
        panic!("{NO_ACTION}");
    };
    assert_eq!(Path::new(&cwd), session.path());
}

#[test]
fn plugin_code_on_a_process_host_resolves_paths_in_the_process_directory() {
    let registry = Arc::new(ToolRegistry::new());
    let host = PluginHost::new(Arc::clone(&registry)).unwrap();

    host.load_source(PLUGIN, &recorder("record()")).unwrap();

    assert_eq!(
        probe(&registry),
        std::env::current_dir().unwrap().join(FILE)
    );
}
