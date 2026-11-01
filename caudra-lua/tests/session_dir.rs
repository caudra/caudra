//! A plugin tool call in a session whose directory is not the process's, as in
//! `caudra serve` or `caudra acp`, acts on the session's files and asks about
//! the same path it acts on.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use caudra_agent::agent::tool_dispatch::{self, Emit};
use caudra_agent::permissions::{PermissionAnswer, PermissionManager, PermissionRequest};
use caudra_agent::tools::test_support::stub_ctx_asking;
use caudra_agent::tools::{ToolContext, ToolRegistry};
use caudra_agent::{AgentEvent, AgentMode, Envelope, EventSender};
use caudra_config::PermissionsConfig;
use caudra_lua::PluginHost;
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
            "the session must run outside the process directory"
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
