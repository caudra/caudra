#[cfg(all(test, caudra_dev_dylib))]
extern crate dev_dylib;

use std::borrow::Cow;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use caudra_agent::agent::tool_dispatch::{self, Emit};
use caudra_agent::permissions::{PermissionManager, TOOL_GUARD_DENIED_PREFIX};
use caudra_agent::session::prompt_submit::{PluginContext, SubmittedPrompt};
use caudra_agent::tools::{
    DEADLINE_EXCEEDED, Deadline, DescriptionContext, ExecFuture, HeaderFuture, HeaderResult,
    ParseError, Tool, ToolAudience, ToolContext, ToolExecResult, ToolFailure, ToolInvocation,
    ToolLive, ToolRegistry, ToolSource, test_support::stub_ctx, timeout_annotation,
};
use caudra_agent::{
    AgentMode, CancelToken, TokenScale, ToolDoneEvent, ToolOutput, ToolOutputLimits,
};
use caudra_config::{
    AlwaysThinking, DefaultEffect, Effect, PermissionsConfig, ToolKey, ToolOutputLines, TouchMode,
};
use caudra_lua::{
    GUARD_FAILED, INVALID_VERDICT, NO_REASON, PluginError, PluginHost, WARM_TOOL_CAP,
};
use caudra_storage::StateDir;
use caudra_storage::id::SessionRef;
use caudra_storage::tool_outputs::ToolOutputStore;
#[cfg(unix)]
use rustix::process::{Pid, test_kill_process_group};
use serde_json::{Value, json};

const NARGS_ERR: &str = r#"'nargs' must be 0, 1, "?", "*", or "+""#;
const TASK_LOCAL_TOOLS_RESERVED: &str =
    "task-local tools are reserved for Caudra's bundled task tool";
const USAGE_TOOL_NAME: &str = "usage_child";
const USAGE_VALUE: &str = "12.3k↑ 456↓ $0.123";
const USAGE_OUTPUT: &str = "usage_done";
const VIEW_IMAGE_PLUGIN: &str = include_str!("../example/view_image.lua");
const TOOL_OUTPUT_SESSION_ID: &str = "CNK1hV6GWoysH3KQMm5wv";
const MANAGED_OUTPUT_PLUGIN: &str = r#"
caudra.api.register_tool({
    name = "managed_output_probe",
    description = "streams managed output",
    schema = { type = "object", properties = {}, additionalProperties = false },
    handler = function(_, ctx)
        local sink, err = ctx:tool_output_sink()
        if not sink then
            return err
        end
        local ok
        ok, err = sink:append("alpha\n")
        if not ok then return err end
        ok, err = sink:append("βeta")
        if not ok then return err end
        local managed_output
        managed_output, err = sink:finish()
        if not managed_output then return err end
        return { llm_output = "placeholder", managed_output = managed_output }
    end,
})

caudra.api.register_tool({
    name = "managed_output_spoof",
    description = "tries to spoof managed output",
    schema = { type = "object", properties = {}, additionalProperties = false },
    handler = function()
        return {
            llm_output = "spoof",
            managed_output = { id = "CNK1hV6GWoysH3KQMm5wx" },
        }
    end,
})

local function managed_metadata_reply(fields)
    return function(_, ctx)
        local sink, err = ctx:tool_output_sink()
        if not sink then return { llm_output = err, is_error = true } end
        local ok
        ok, err = sink:append("streamed metadata output")
        if not ok then return { llm_output = err, is_error = true } end
        local managed_output
        managed_output, err = sink:finish()
        if not managed_output then return { llm_output = err, is_error = true } end
        fields.managed_output = managed_output
        return fields
    end
end

caudra.api.register_tool({
    name = "managed_output_bad_limits",
    description = "returns malformed limits with managed output",
    schema = { type = "object", properties = {}, additionalProperties = false },
    handler = managed_metadata_reply({ llm_output = "placeholder", output_limits = "bad" }),
})

caudra.api.register_tool({
    name = "managed_output_bad_image",
    description = "returns a malformed image with managed output",
    schema = { type = "object", properties = {}, additionalProperties = false },
    handler = managed_metadata_reply({ llm_output = "placeholder", image = "bad" }),
})

caudra.api.register_tool({
    name = "managed_output_intentional_error",
    description = "returns an intentional error with managed output",
    schema = { type = "object", properties = {}, additionalProperties = false },
    handler = managed_metadata_reply({ llm_output = "intentional", is_error = true }),
})
"#;

/// Lua tools cannot publish `ToolLive::Usage` (only the subagent relay does), so
/// a native stub stands in for one.
struct UsageTool;

impl ToolInvocation for UsageTool {
    fn start_header(&self, _root: &Path) -> HeaderFuture {
        HeaderFuture::Ready(HeaderResult::plain(USAGE_TOOL_NAME.into()))
    }

    fn execute<'a>(self: Box<Self>, ctx: &'a ToolContext) -> ExecFuture<'a> {
        Box::pin(async move {
            if let Some(sink) = &ctx.live_sink {
                let _ = sink.send(ToolLive::Usage(USAGE_VALUE.into()));
            }
            ToolExecResult::from(Ok::<_, String>(ToolOutput::Plain(USAGE_OUTPUT.into())))
        })
    }
}

impl Tool for UsageTool {
    fn name(&self) -> &str {
        USAGE_TOOL_NAME
    }

    fn description(&self, _ctx: &DescriptionContext) -> Cow<'_, str> {
        "emits usage".into()
    }

    fn schema(&self) -> Value {
        json!({"type": "object", "properties": {}, "additionalProperties": false})
    }

    fn parse(&self, _input: &Value) -> Result<Box<dyn ToolInvocation>, ParseError> {
        Ok(Box::new(UsageTool))
    }
}

fn fresh_registry() -> Arc<ToolRegistry> {
    Arc::new(ToolRegistry::new())
}

fn view_image_host() -> (Arc<ToolRegistry>, PluginHost) {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    host.load_source("view_image", VIEW_IMAGE_PLUGIN).unwrap();
    (reg, host)
}

fn exec_tool(reg: &ToolRegistry, name: &str, input: serde_json::Value) -> Result<String, String> {
    exec_tool_in(reg, name, input, None)
}

fn exec_tool_in(
    reg: &ToolRegistry,
    name: &str,
    input: serde_json::Value,
    registry_override: Option<Arc<ToolRegistry>>,
) -> Result<String, String> {
    exec_output_in(reg, name, input, registry_override).map(|out| match out {
        caudra_agent::ToolOutput::Plain(s) => s.text,
        other => panic!("unexpected output: {other:?}"),
    })
}

fn exec_tool_output(
    reg: &ToolRegistry,
    name: &str,
    input: serde_json::Value,
) -> Result<caudra_agent::ToolOutput, String> {
    exec_output_in(reg, name, input, None)
}

fn exec_output_in(
    reg: &ToolRegistry,
    name: &str,
    input: serde_json::Value,
    registry_override: Option<Arc<ToolRegistry>>,
) -> Result<caudra_agent::ToolOutput, String> {
    let entry = reg
        .get(name)
        .unwrap_or_else(|| panic!("tool {name} not registered"));
    let inv = entry.tool.parse(&input).expect("parse failed");
    let mut ctx = caudra_agent::tools::test_support::stub_ctx(&caudra_agent::AgentMode::Build);
    if let Some(r) = registry_override {
        ctx.registry = r;
    }
    smol::block_on(async { inv.execute(&ctx).await }).output
}

const ECHO_PLUGIN: &str = r#"
caudra.api.register_tool({
    name = "echo_",
    description = "echo",
    schema = {
        type = "object",
        properties = { msg = { type = "string" } },
        required = { "msg" }
    },
    audiences = { "main" },
    handler = function(input, ctx)
        return input.msg
    end
})
"#;

const MINIMAL_SCHEMA: &str =
    r#"{ type = "object", properties = {}, additionalProperties = false }"#;

const STRING_FIELD_SCHEMA: &str = r#"{
    type = "object",
    properties = { url = { type = "string" } },
    required = { "url" },
}"#;

const INVALID_PERMISSION_SCOPE_ERR: &str = "not in schema properties or not type 'string'";
const BAD_NAME_SRC: &str = r#"name = "bad name!", description = "test""#;
const EMPTY_DESC_SRC: &str = r#"name = "valid_name", description = """#;
const EMPTY_AUD_SRC: &str = r#"name = "no_aud", description = "test", audiences = {}"#;
const UNKNOWN_AUD_SRC: &str =
    r#"name = "bad_aud", description = "test", audiences = { "wurkflow" }"#;
const STRING_EXAMPLES_SRC: &str = r#"name = "ex_bad", description = "test", examples = "[]""#;
const TIMEOUT_FIELD_NOT_IN_SCHEMA_SRC: &str = r#"name = "to_bad", description = "test", start_annotation = { field = "timeout", kind = "timeout" }"#;
const SCOPE_MISSING_FIELD_SRC: &str =
    r#"name = "bad_scope", description = "test", permission_scopes = "nonexistent""#;
const SCOPE_NON_STRING_FIELD_SRC: &str =
    r#"name = "bad_scope", description = "test", permission_scopes = "count""#;
const OLD_SCOPE_KEY_SRC: &str =
    r#"name = "old_key", description = "test", permission_scope = "url""#;
const WRONG_TYPE_SCOPES_SRC: &str =
    r#"name = "num_scope", description = "test", permission_scopes = 42"#;
const NON_STRING_FIELD_SCHEMA: &str = r#"{
    type = "object",
    properties = { count = { type = "integer" } },
    required = { "count" },
}"#;

const CODE_SCHEMA: &str = r#"{
    type = "object",
    properties = { code = { type = "string" } },
    required = { "code" },
}"#;

const TIMEOUT_SCHEMA: &str = r#"{
    type = "object",
    properties = { timeout = { type = "integer" } },
    required = { "timeout" },
}"#;

const ARRAY_SCHEMA: &str = r#"{
    type = "object",
    properties = { edits = { type = "array", items = { type = "integer" } } },
    required = { "edits" },
}"#;

const START_ANNOTATION_COUNT_NON_ARRAY_SRC: &str =
    r#"name = "sa_bad", description = "test", start_annotation = "name""#;
const STRING_NAME_SCHEMA: &str = r#"{
    type = "object",
    properties = { name = { type = "string" } },
    required = { "name" },
}"#;
const JOB_BAD_CWD: &str = "~/definitely/not/a/dir";
const JOB_BAD_CWD_ERR_PREFIX: &str = "cwd is not a directory: ";
const NIL_WITHOUT_JOBS_ERR: &str =
    "handler returned nil without calling ctx:finish() or starting jobs";
const FINISH_CALLED_TWICE_ERR: &str = "ctx:finish() already called";
const DEADLINE_ALREADY_SET_ERR: &str = "ctx:set_deadline() already called";
const TIMED_OUT_SUBSTR: &str = "timed out";
const ALREADY_CALLED_ERR: &str = "already called";
const UNKNOWN_FIELD_ERR: &str = "unknown field";
const PERMISSION_DENIED_MSG: &str = "permission denied";
const TIMEOUT_WORDS: &str = "timeout";
const CANCELLED_WORDS: &str = "cancelled";
const PLUGIN_NOT_LOADED_ERR: &str = "plugin not loaded";
const TOOL_NOT_FOUND_ERR: &str = "tool not found";
const EMPTY_PLUGIN_SRC: &str = "";
const PROBE_PLUGIN_NAME: &str = "failure_probe";
const PROBE_RETURNS: &str = "probe_returns";
const PROBE_REPORTS: &str = "probe_reports";
const PROBE_RAISES: &str = "probe_raises";
const PROBE_MALFORMED: &str = "probe_malformed";
const PROBE_KILLED: &str = "probe_killed";
const PROBE_PARKS: &str = "probe_parks";
const PROBE_ANSWERS_LATE: &str = "probe_answers_late";
const PROBE_MESSAGE: &str = "probe message";
/// Each tool ends the way its name says, in its `message` where it has words.
const FAILURE_PROBE_PLUGIN: &str = r#"
local schema = {
    type = "object",
    properties = { message = { type = "string" } },
    required = { "message" },
}
caudra.api.register_tool({
    name = "probe_returns",
    description = "returns its message",
    schema = schema,
    handler = function(input) return input.message end,
})
caudra.api.register_tool({
    name = "probe_reports",
    description = "reports its message as an error",
    schema = schema,
    handler = function(input) return { llm_output = input.message, is_error = true } end,
})
caudra.api.register_tool({
    name = "probe_raises",
    description = "raises its message",
    schema = schema,
    handler = function(input) error(input.message, 0) end,
})
caudra.api.register_tool({
    name = "probe_malformed",
    description = "returns what no handler may",
    schema = schema,
    handler = function() return 42 end,
})
caudra.api.register_tool({
    name = "probe_killed",
    description = "spins past a deadline that lapses at once",
    schema = schema,
    handler = function(_, ctx)
        ctx:set_deadline(0)
        while true do end
    end,
})
caudra.api.register_tool({
    name = "probe_parks",
    description = "waits on a job past a deadline that lapses at once",
    schema = schema,
    handler = function(_, ctx)
        ctx:set_deadline(0)
        caudra.fn.jobstart("sleep 30")
        return nil
    end,
})
caudra.api.register_tool({
    name = "probe_answers_late",
    description = "reports its message past a deadline that lapses at once",
    schema = schema,
    handler = function(input, ctx)
        ctx:set_deadline(0)
        return { llm_output = input.message, is_error = true }
    end,
})
"#;

#[test]
fn stdlib_globals_accessible() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();

    for global in &["os", "debug", "string", "table", "math"] {
        let source =
            format!(r#"if {global} == nil then error("stdlib missing: {global} is nil") end"#);
        host.load_source(&format!("stdlib_check_{global}"), &source)
            .unwrap_or_else(|e| panic!("stdlib check for {global} failed: {e}"));
    }
}

#[test]
fn dangerous_globals_blocked() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();

    for global in &["io", "package"] {
        let source =
            format!(r#"if {global} ~= nil then error("sandbox leak: {global} is not nil") end"#);
        host.load_source(&format!("sandbox_check_{global}"), &source)
            .unwrap_or_else(|e| panic!("sandbox check for {global} failed: {e}"));
    }
}

#[test]
fn register_echo_tool() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    host.load_source("echo_plugin", ECHO_PLUGIN).unwrap();

    let entry = reg.get("echo_").expect("echo_ tool not registered");
    assert_eq!(entry.tool.name(), "echo_");
    assert!(
        matches!(entry.source, ToolSource::Lua { ref plugin, .. } if plugin.as_ref() == "echo_plugin"),
    );
    assert_eq!(entry.tool.tool_kind(), None);

    let out = exec_tool(&reg, "echo_", serde_json::json!({"msg": "hello"})).unwrap();
    assert_eq!(out, "hello");
}

const LIMITED_OUTPUT_PLUGIN: &str = r#"
caudra.api.register_tool({
    name = "limited_output",
    description = "returns full output with host limits",
    schema = { type = "object", properties = {}, additionalProperties = false },
    handler = function()
        local lines = {}
        for i = 1, 30 do
            lines[i] = "line-" .. i .. "-" .. string.rep("x", 40)
        end
        return {
            llm_output = table.concat(lines, "\n"),
            output_limits = { max_lines = 8, max_bytes = 360 },
        }
    end,
})
"#;

#[test]
fn lua_output_limits_are_applied_centrally_and_full_output_is_stored() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    host.load_source("limited_output_plugin", LIMITED_OUTPUT_PLUGIN)
        .unwrap();
    let input = json!({});
    let expected = (1..=30)
        .map(|line| format!("line-{line}-{}", "x".repeat(40)))
        .collect::<Vec<_>>()
        .join("\n");
    let limits = ToolOutputLimits {
        max_lines: 8,
        max_bytes: 360,
    };

    let entry = reg.get("limited_output").unwrap();
    let raw = smol::block_on(entry.tool.parse(&input).unwrap().execute(
        &caudra_agent::tools::test_support::stub_ctx(&caudra_agent::AgentMode::Build),
    ));
    assert_eq!(raw.output_limits, Some(limits));
    assert_eq!(raw.output.unwrap().as_text(), expected);

    let temp = tempfile::tempdir().unwrap();
    let store = Arc::new(ToolOutputStore::new(StateDir::from_path(
        temp.path().to_path_buf(),
    )));
    let session = SessionRef::generate();
    save_output_owner(&temp, &session);
    let mut ctx = caudra_agent::tools::test_support::stub_ctx(&caudra_agent::AgentMode::Build);
    ctx.config.max_output_lines = 1_000;
    ctx.config.max_output_bytes = 100_000;
    ctx.session_id = Some(session.clone());
    ctx.tool_output_store = Some(Arc::clone(&store));

    let done = smol::block_on(caudra_agent::agent::tool_dispatch::run(
        &reg,
        None,
        "limited-1".into(),
        "limited_output",
        &input,
        &ctx,
        caudra_agent::agent::tool_dispatch::Emit::Silent,
    ));

    assert_eq!(done.output_limits, Some(limits));
    assert!(done.output.as_text().len() <= limits.max_bytes);
    assert!(done.output.as_text().lines().count() <= limits.max_lines);
    let output_ref = done.output_ref.unwrap();
    assert_eq!(
        store
            .read(session.id(), output_ref.id, 1, 2_000)
            .unwrap()
            .text,
        expected
    );
}

const SESSION_PLUGIN: &str = r#"
caudra.api.register_tool({
    name = "whoami",
    description = "reports the calling session",
    schema = { type = "object", properties = {}, additionalProperties = false },
    handler = function(_, ctx)
        local id, err = ctx:session_id()
        if err then
            return "err:" .. err
        end
        return "id:" .. tostring(id)
    end,
})
"#;

fn exec_with_ctx(
    reg: &ToolRegistry,
    name: &str,
    input: serde_json::Value,
    ctx: &ToolContext,
) -> Result<String, String> {
    exec_result_with_ctx(reg, name, input, ctx)
        .output
        .map(|out| match out {
            caudra_agent::ToolOutput::Plain(s) => s.text,
            other => panic!("unexpected output: {other:?}"),
        })
}

fn exec_result_with_ctx(
    reg: &ToolRegistry,
    name: &str,
    input: serde_json::Value,
    ctx: &ToolContext,
) -> ToolExecResult {
    let entry = reg
        .get(name)
        .unwrap_or_else(|| panic!("tool {name} not registered"));
    let inv = entry.tool.parse(&input).expect("parse failed");
    smol::block_on(async { inv.execute(ctx).await })
}

/// The point of the whole thing: a handler learns who called it without
/// asking `caudra.session.current()`, which answers with whoever is focused.
#[test]
fn handler_reads_the_calling_session() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    host.load_source("session_plugin", SESSION_PLUGIN).unwrap();

    let session = SessionRef::generate();
    let mut ctx = caudra_agent::tools::test_support::stub_ctx(&caudra_agent::AgentMode::Build);
    ctx.session_id = Some(session.clone());

    let out = exec_with_ctx(&reg, "whoami", json!({}), &ctx).unwrap();
    assert_eq!(
        out,
        format!("id:{}", session.id()),
        "lua must see the calling session, not whoever is focused"
    );
}

#[test]
fn handler_without_a_session_gets_nil_and_no_error() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    host.load_source("session_plugin", SESSION_PLUGIN).unwrap();

    let ctx = caudra_agent::tools::test_support::stub_ctx(&caudra_agent::AgentMode::Build);
    assert_eq!(
        exec_with_ctx(&reg, "whoami", json!({}), &ctx).unwrap(),
        "id:nil"
    );
}

#[test]
fn managed_output_sink_requires_session_and_store() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    host.load_source("managed_output_plugin", MANAGED_OUTPUT_PLUGIN)
        .unwrap();
    let mut ctx = caudra_agent::tools::test_support::stub_ctx(&caudra_agent::AgentMode::Build);

    let without_session = exec_with_ctx(&reg, "managed_output_probe", json!({}), &ctx).unwrap();
    assert!(
        without_session.contains("requires a session"),
        "got: {without_session}"
    );

    ctx.session_id = Some(TOOL_OUTPUT_SESSION_ID.parse().unwrap());
    let without_store = exec_with_ctx(&reg, "managed_output_probe", json!({}), &ctx).unwrap();
    assert!(
        without_store.contains("store is unavailable"),
        "got: {without_store}"
    );
}

#[test]
fn managed_output_finish_reference_propagates_from_lua() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    host.load_source("managed_output_plugin", MANAGED_OUTPUT_PLUGIN)
        .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let store = Arc::new(ToolOutputStore::new(StateDir::from_path(
        temp.path().to_path_buf(),
    )));
    let session: SessionRef = TOOL_OUTPUT_SESSION_ID.parse().unwrap();
    save_output_owner(&temp, &session);
    let mut ctx = caudra_agent::tools::test_support::stub_ctx(&caudra_agent::AgentMode::Build);
    ctx.session_id = Some(session.clone());
    ctx.tool_output_store = Some(Arc::clone(&store));

    let result = exec_result_with_ctx(&reg, "managed_output_probe", json!({}), &ctx);

    assert_eq!(result.output.unwrap().as_text(), "placeholder");
    assert!(result.model_output_from_ref);
    let output_ref = result.output_ref.unwrap();
    assert_eq!(output_ref.byte_count, "alpha\nβeta".len());
    assert_eq!(output_ref.line_count, 2);
    assert_eq!(
        store.load_text(session.id(), output_ref.id).unwrap(),
        "alpha\nβeta"
    );
}

#[test]
fn lua_table_cannot_spoof_managed_output_reference() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    host.load_source("managed_output_plugin", MANAGED_OUTPUT_PLUGIN)
        .unwrap();

    let result = exec_result_with_ctx(
        &reg,
        "managed_output_spoof",
        json!({}),
        &caudra_agent::tools::test_support::stub_ctx(&caudra_agent::AgentMode::Build),
    );

    assert_eq!(result.output.unwrap().as_text(), "spoof");
    assert!(result.output_ref.is_none());
    assert!(!result.model_output_from_ref);
}

#[test_case::test_case("managed_output_bad_limits", "output_limits" ; "limits")]
#[test_case::test_case("managed_output_bad_image", "image" ; "image")]
fn malformed_host_metadata_drops_managed_ref_without_overwriting_validation(
    tool: &str,
    expected: &str,
) {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    host.load_source("managed_output_plugin", MANAGED_OUTPUT_PLUGIN)
        .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let store = Arc::new(ToolOutputStore::new(StateDir::from_path(
        temp.path().to_path_buf(),
    )));
    let session = SessionRef::generate();
    save_output_owner(&temp, &session);
    let mut ctx = caudra_agent::tools::test_support::stub_ctx(&caudra_agent::AgentMode::Build);
    ctx.session_id = Some(session);
    ctx.tool_output_store = Some(store);

    let done = smol::block_on(caudra_agent::agent::tool_dispatch::run(
        &reg,
        None,
        "managed-invalid".into(),
        tool,
        &json!({}),
        &ctx,
        caudra_agent::agent::tool_dispatch::Emit::Silent,
    ));

    assert!(done.is_error);
    assert!(done.output.as_text().contains(expected));
    assert!(
        !done
            .output
            .as_text()
            .contains("Failed to load streamed tool output")
    );
    assert!(done.output_ref.is_none());
    assert!(!done.model_output_from_ref);
}

#[test]
fn intentional_streamed_error_keeps_and_loads_managed_ref() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    host.load_source("managed_output_plugin", MANAGED_OUTPUT_PLUGIN)
        .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let store = Arc::new(ToolOutputStore::new(StateDir::from_path(
        temp.path().to_path_buf(),
    )));
    let session = SessionRef::generate();
    save_output_owner(&temp, &session);
    let mut ctx = caudra_agent::tools::test_support::stub_ctx(&caudra_agent::AgentMode::Build);
    ctx.session_id = Some(session);
    ctx.tool_output_store = Some(store);

    let done = smol::block_on(caudra_agent::agent::tool_dispatch::run(
        &reg,
        None,
        "managed-error".into(),
        "managed_output_intentional_error",
        &json!({}),
        &ctx,
        caudra_agent::agent::tool_dispatch::Emit::Silent,
    ));

    assert!(done.is_error);
    assert_eq!(done.output.as_text(), "streamed metadata output");
    assert!(done.output_ref.is_some());
    assert!(!done.model_output_from_ref);
}

fn save_output_owner(temp: &tempfile::TempDir, session: &SessionRef) {
    caudra_agent::tools::test_support::save_output_owner(
        &StateDir::from_path(temp.path().to_path_buf()),
        session.id(),
    );
}

#[test]
fn unload_round_trip() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();

    host.load_source("unload_test", ECHO_PLUGIN).unwrap();
    assert!(reg.has("echo_"));

    host.unload("unload_test").unwrap();
    assert!(!reg.has("echo_"));
}

#[test]
fn malformed_permission_scope_callback_forces_exact_review() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let source = format!(
        r#"
caudra.api.register_tool({{
    name = "malformed_scopes",
    description = "test",
    schema = {STRING_FIELD_SCHEMA},
    permission_scopes = function()
        return {{ scopes = {{ [1] = "safe", [3] = "hidden" }}, force_prompt = false }}
    end,
    handler = function() return "ok" end,
}})
"#
    );
    host.load_source("malformed_scopes", &source).unwrap();
    let input = json!({"url": "secret"});
    let invocation = reg
        .get("malformed_scopes")
        .unwrap()
        .tool
        .parse(&input)
        .unwrap();

    let scopes =
        smol::block_on(invocation.permission_scopes(&stub_ctx(&AgentMode::Build))).unwrap();
    assert!(scopes.force_prompt);
    assert_eq!(scopes.scopes, [input.to_string()]);
}

#[test]
fn lua_tool_contract_changes_with_plugin_implementation() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let source = |result: &str| {
        format!(
            r#"
caudra.api.register_tool({{
    name = "contract_probe",
    description = "test",
    schema = {MINIMAL_SCHEMA},
    handler = function() return "{result}" end,
}})
"#
        )
    };
    host.load_source("contract_plugin", &source("one")).unwrap();
    let first_entry = reg.get("contract_probe").unwrap();
    let old_invocation = first_entry.tool.parse(&json!({})).unwrap();
    let first = match first_entry.source {
        ToolSource::Lua { contract, .. } => contract,
        ToolSource::Native { .. } | ToolSource::Mcp { .. } => unreachable!(),
    };

    host.load_source("contract_plugin", &source("two")).unwrap();
    let second = match reg.get("contract_probe").unwrap().source {
        ToolSource::Lua { contract, .. } => contract,
        ToolSource::Native { .. } | ToolSource::Mcp { .. } => unreachable!(),
    };

    assert_ne!(first, second);
    let context = caudra_agent::tools::test_support::stub_ctx(&caudra_agent::AgentMode::Build);
    let error = smol::block_on(old_invocation.execute(&context))
        .output
        .unwrap_err();
    assert!(error.contains("implementation changed"));
}

#[test]
fn lua_tool_contract_changes_with_required_module() {
    let directory = tempfile::tempdir().unwrap();
    let init = directory.path().join("init.lua");
    let module = directory.path().join("helper.lua");
    let source = format!(
        r#"
caudra.api.register_tool({{
    name = "module_contract_probe",
    description = "test",
    schema = {MINIMAL_SCHEMA},
    handler = function() return "ok" end,
}})
"#
    );
    std::fs::write(&init, &source).unwrap();
    std::fs::write(&module, "return 'one'").unwrap();
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    host.load_plugin_file(&init).unwrap();
    let first = match reg.get("module_contract_probe").unwrap().source {
        ToolSource::Lua { contract, .. } => contract,
        ToolSource::Native { .. } | ToolSource::Mcp { .. } => unreachable!(),
    };

    std::fs::write(&module, "return 'two'").unwrap();
    host.load_plugin_file(&init).unwrap();
    let second = match reg.get("module_contract_probe").unwrap().source {
        ToolSource::Lua { contract, .. } => contract,
        ToolSource::Native { .. } | ToolSource::Mcp { .. } => unreachable!(),
    };

    assert_ne!(first, second);
}

const PERMISSION_RULE_SRC: &str =
    r#"caudra.api.register_permission_rule({ tool = "edit", scope = "/tmp/x/**" })"#;
const NO_RULE_SRC: &str = "local _ = 1";

#[test]
fn permission_rule_lands_in_store_and_unload_clears() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();

    host.load_source("perm_plugin", PERMISSION_RULE_SRC)
        .unwrap();
    let rules = host.plugin_rules().snapshot();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].tool, ToolKey::native("edit"));
    assert_eq!(rules[0].scope.as_deref(), Some("/tmp/x/**"));
    assert_eq!(rules[0].effect, Effect::Allow);

    host.unload("perm_plugin").unwrap();
    assert!(host.plugin_rules().snapshot().is_empty());
}

#[test]
fn permission_rule_failed_load_leaves_store_empty() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();

    let src = format!("{PERMISSION_RULE_SRC}\nerror('boom after rule')");
    let err = host
        .load_source("perm_broken", &src)
        .expect_err("expected lua error");
    assert!(matches!(err, PluginError::Lua { .. }));
    assert!(host.plugin_rules().snapshot().is_empty());
}

#[test]
fn reload_clears_stale_rules_of_that_plugin_only() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();

    host.load_source("perm_a", PERMISSION_RULE_SRC).unwrap();
    host.load_source(
        "perm_b",
        r#"caudra.api.register_permission_rule({ tool = "write", scope = "/tmp/y/**", effect = "deny" })"#,
    )
    .unwrap();
    assert_eq!(host.plugin_rules().snapshot().len(), 2);

    host.load_source("perm_a", NO_RULE_SRC).unwrap();
    let rules = host.plugin_rules().snapshot();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].tool, ToolKey::native("write"));
    assert_eq!(rules[0].scope.as_deref(), Some("/tmp/y/**"));
    assert_eq!(rules[0].effect, Effect::Deny);
}

#[test]
fn project_init_rejects_allow_permission_rule() {
    let host = PluginHost::new(fresh_registry()).unwrap();
    let err = host
        .send_run_init_lua(
            PERMISSION_RULE_SRC.to_owned(),
            "project/init.lua".to_owned(),
            None,
        )
        .expect_err("project allow must be rejected");

    assert!(
        err.to_string().contains("may register deny rules only"),
        "got: {err}"
    );
    assert!(host.plugin_rules().snapshot().is_empty());
}

#[test]
fn project_init_accepts_deny_permission_rule() {
    let host = PluginHost::new(fresh_registry()).unwrap();
    host.send_run_init_lua(
        r#"caudra.api.register_permission_rule({ tool = "write", scope = "/tmp/project/**", effect = "deny" })"#
            .to_owned(),
        "project/init.lua".to_owned(),
        None,
    )
    .unwrap();

    let rules = host.plugin_rules().snapshot();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].tool, ToolKey::native("write"));
    assert_eq!(rules[0].scope.as_deref(), Some("/tmp/project/**"));
    assert_eq!(rules[0].effect, Effect::Deny);
}

#[test]
fn user_plugin_without_manifest_rejects_allow_permission_rule() {
    let dir = tempfile::tempdir().unwrap();
    let init = dir.path().join("init.lua");
    std::fs::write(&init, PERMISSION_RULE_SRC).unwrap();
    let host = PluginHost::new(fresh_registry()).unwrap();

    let err = host
        .load_plugin_file(&init)
        .expect_err("untrusted user plugin allow must be rejected");
    assert!(
        err.to_string().contains("may register deny rules only"),
        "got: {err}"
    );
    assert!(host.plugin_rules().snapshot().is_empty());
}

#[test]
fn user_plugin_with_valid_manifest_accepts_allow_permission_rule() {
    let dir = tempfile::tempdir().unwrap();
    let init = dir.path().join("init.lua");
    std::fs::write(&init, PERMISSION_RULE_SRC).unwrap();
    std::fs::write(dir.path().join("plugin.toml"), "").unwrap();
    let host = PluginHost::new(fresh_registry()).unwrap();

    host.load_plugin_file(&init).unwrap();
    let rules = host.plugin_rules().snapshot();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].effect, Effect::Allow);
}

#[test_case::test_case(r#"{ tool = "srv.tool", scope = "/x/**" }"#, "only native tools are allowed" ; "mcp_tool")]
#[test_case::test_case(r#"{ tool = "mcp:srv", scope = "/x/**" }"#, "invalid tool name" ; "invalid_tool_chars")]
#[test_case::test_case(r#"{ tool = "*", scope = "/x/**" }"#, "only native tools are allowed" ; "wildcard_tool")]
#[test_case::test_case(r#"{ scope = "/x/**" }"#, "'tool' must be a native tool name string" ; "missing_tool")]
#[test_case::test_case(r#"{ tool = "edit" }"#, "'scope' must be a string" ; "missing_scope")]
#[test_case::test_case(r#"{ tool = "edit", scope = "" }"#, "'scope' must be non-empty" ; "empty_scope")]
#[test_case::test_case(r#"{ tool = "edit", scope = "/x/**", effect = "maybe" }"#, "invalid effect 'maybe'" ; "bad_effect")]
#[test_case::test_case(r#"{ tool = "edit", scope = "/x/**", bogus = 1 }"#, "unknown key 'bogus'" ; "unknown_key")]
fn permission_rule_validation_rejects(spec: &str, expected_err: &str) {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let err = host
        .load_source(
            "perm_invalid",
            &format!("caudra.api.register_permission_rule({spec})"),
        )
        .expect_err("expected validation error");
    assert!(matches!(err, PluginError::Lua { .. }));
    assert!(err.to_string().contains(expected_err), "got: {err}");
}

#[test_case::test_case(BAD_NAME_SRC, MINIMAL_SCHEMA, "invalid name" ; "invalid_tool_name")]
#[test_case::test_case(EMPTY_DESC_SRC, MINIMAL_SCHEMA, "description must be non-empty" ; "empty_description")]
#[test_case::test_case(EMPTY_AUD_SRC, MINIMAL_SCHEMA, "audiences" ; "empty_audiences")]
#[test_case::test_case(UNKNOWN_AUD_SRC, MINIMAL_SCHEMA, "unknown audience" ; "unknown_audience")]
#[test_case::test_case(STRING_EXAMPLES_SRC, MINIMAL_SCHEMA, "'examples' must be a table" ; "string_examples")]
#[test_case::test_case(TIMEOUT_FIELD_NOT_IN_SCHEMA_SRC, MINIMAL_SCHEMA, "not type 'integer'" ; "timeout_field_not_in_schema")]
#[test_case::test_case(SCOPE_MISSING_FIELD_SRC, STRING_FIELD_SCHEMA, INVALID_PERMISSION_SCOPE_ERR ; "permission_scopes_missing_field")]
#[test_case::test_case(SCOPE_NON_STRING_FIELD_SRC, NON_STRING_FIELD_SCHEMA, INVALID_PERMISSION_SCOPE_ERR ; "permission_scopes_non_string_field")]
#[test_case::test_case(OLD_SCOPE_KEY_SRC, MINIMAL_SCHEMA, "'permission_scope' was removed" ; "old_permission_scope_key")]
#[test_case::test_case(WRONG_TYPE_SCOPES_SRC, MINIMAL_SCHEMA, "'permission_scopes' must be a string field name or a function" ; "permission_scopes_wrong_type")]
fn registration_validation_rejects(fields: &str, schema: &str, expected_err: &str) {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            {fields},
            schema = {schema},
            handler = function(input, ctx) return "" end
        }})"#,
    );
    let err = host
        .load_source("validation_test", &src)
        .expect_err("expected validation error");
    assert!(matches!(err, PluginError::Lua { .. }));
    assert!(err.to_string().contains(expected_err), "got: {err}");
}

#[test]
fn permission_scopes_valid_string_field_accepted() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();

    let src = format!(
        r#"caudra.api.register_tool({{
            name = "ok_scope",
            description = "test",
            schema = {STRING_FIELD_SCHEMA},
            permission_scopes = "url",
            handler = function() return "" end
        }})"#,
    );
    host.load_source("ok_scope_plugin", &src).unwrap();
    assert!(reg.has("ok_scope"));
}

#[test]
fn tool_kind_flows_to_trait() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();

    let src = format!(
        r#"caudra.api.register_tool({{
            name = "my_fetcher",
            description = "fetches things",
            schema = {MINIMAL_SCHEMA},
            kind = "fetch",
            handler = function() return "" end
        }})"#,
    );
    host.load_source("kind_plugin", &src).unwrap();
    let entry = reg.get("my_fetcher").expect("tool not registered");
    assert_eq!(entry.tool.tool_kind(), Some("fetch"));
}

/// `get_tool` handles are the boundary between plugins: they never throw
/// (errors become nil) and their returns are normalized, so a composing
/// caller like batch needs no pcall of its own.
#[test]
fn get_tool_returns_normalized_header_and_restore_handles() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();

    let src = format!(
        r#"
        caudra.api.register_tool({{
            name = "styled_tool",
            description = "t",
            schema = {STRING_FIELD_SCHEMA},
            handler = function() return "ok" end,
            header = function(input) return "H:" .. input.url end,
            restore = function(input)
                if input.with_body then
                    local b = caudra.ui.buf()
                    b:line("body")
                    return {{ body = b }}
                end
                return {{}}
            end,
        }})
        caudra.api.register_tool({{
            name = "throwing_tool",
            description = "t",
            schema = {MINIMAL_SCHEMA},
            handler = function() return "ok" end,
            header = function() error("kaboom") end,
            restore = function() error("kaboom") end,
        }})
        caudra.api.register_tool({{
            name = "handle_probe",
            description = "p",
            schema = {MINIMAL_SCHEMA},
            handler = function()
                local t = caudra.api.get_tool("styled_tool")
                if not t then return nil, "not found" end
                local thrower = caudra.api.get_tool("throwing_tool")
                local h = t.header({{ url = "abc" }})
                return table.concat({{
                    t.name,
                    h[1][1] .. "/" .. h[1][2],
                    type(t.restore({{}}, "", false, nil)),
                    type(t.restore({{ with_body = true }}, "", false, nil)),
                    tostring(thrower.header({{}}) == nil),
                    tostring(thrower.restore({{}}, "", false, nil) == nil),
                    tostring(caudra.api.get_tool("nope_tool") == nil),
                    type(caudra.api.get_tool("handle_probe").header),
                }}, "|")
            end
        }})
        "#,
    );
    host.load_source("get_tool_plugin", &src).unwrap();

    let out = exec_tool(&reg, "handle_probe", serde_json::json!({})).unwrap();
    assert_eq!(
        out,
        "styled_tool|H:abc/tool|nil|userdata|true|true|true|nil"
    );
}

#[test]
fn handler_state_flows_to_tool_output_and_serde() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "stateful",
            description = "t",
            schema = {MINIMAL_SCHEMA},
            handler = function()
                return {{ llm_output = "done", state = {{ n = 3, tag = "hi" }} }}
            end
        }})"#,
    );
    host.load_source("state_plugin", &src).unwrap();

    let entry = reg.get("stateful").unwrap();
    let inv = entry.tool.parse(&serde_json::json!({})).unwrap();
    let ctx = caudra_agent::tools::test_support::stub_ctx(&caudra_agent::AgentMode::Build);
    let out = smol::block_on(async { inv.execute(&ctx).await })
        .output
        .unwrap();
    let expected = serde_json::json!({ "n": 3, "tag": "hi" });
    assert_eq!(out.state(), Some(&expected));

    let json = serde_json::to_string(&out).unwrap();
    let parsed: caudra_agent::ToolOutput = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.state(), Some(&expected), "state must survive serde");
}

/// Restores `tool` from `src` and returns the snapshot's concatenated text.
fn restore_snapshot_text(
    src: &str,
    tool: &str,
    clicks: Vec<usize>,
    state: Option<serde_json::Value>,
) -> String {
    let host = PluginHost::new(fresh_registry()).unwrap();
    host.load_source("restore_plugin", src).unwrap();
    let handle = host.event_handle();
    let (tx, rx) = flume::unbounded();

    handle.request_restore(
        caudra_lua::RestoreItem {
            tool: Arc::from(tool),
            tool_use_id: "restore_id".to_owned(),
            output: "ok".to_owned(),
            input: serde_json::json!({}),
            is_error: false,
            tool_output_lines: ToolOutputLines::default(),
            theme_gen: None,
            clicks,
            state,
            lua_provenance: None,
        },
        caudra_agent::EventSender::new(tx, 0),
    );
    handle.wait_restore_complete_for_test();

    let mut text = String::new();
    for env in rx.drain() {
        if let caudra_agent::AgentEvent::ToolSnapshot { snapshot, .. } = env.event {
            for line in snapshot.lines.iter() {
                for span in &line.spans {
                    text.push_str(&span.text);
                }
            }
        }
    }
    text
}

#[test_case::test_case(true, "n=3 tag=hi" ; "state_present")]
#[test_case::test_case(false, "no state" ; "state_absent_falls_back")]
fn restore_reads_persisted_state(with_state: bool, expected: &str) {
    let state = with_state.then(|| serde_json::json!({ "n": 3, "tag": "hi" }));
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "state_restore",
            description = "t",
            schema = {MINIMAL_SCHEMA},
            handler = function() return "ok" end,
            restore = function(input, output, is_error, rctx)
                local buf = caudra.ui.buf()
                local s = rctx:state()
                if s == nil then
                    buf:line("no state")
                else
                    buf:line("n=" .. tostring(s.n) .. " tag=" .. s.tag)
                end
                return buf
            end
        }})"#,
    );
    let text = restore_snapshot_text(&src, "state_restore", Vec::new(), state);
    assert!(text.contains(expected), "expected {expected:?} in: {text}");
}

#[test]
fn restore_ctx_is_userdata_with_gated_capabilities() {
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "ctx_restore",
            description = "t",
            schema = {MINIMAL_SCHEMA},
            handler = function() return "ok" end,
            restore = function(input, output, is_error, rctx)
                local cfg, cfg_err = rctx:config()
                local _, fin_err = rctx:finish("x")
                local _, dl_err = rctx:set_deadline(5)
                local parts = {{
                    rctx:state().tag,
                    type(rctx:tool_output_lines()) == "table" and "tol_ok" or "tol_bad",
                    (cfg == nil and cfg_err ~= nil) and "config_err" or "config_ok",
                    fin_err ~= nil and "finish_err" or "finish_ok",
                    dl_err ~= nil and "deadline_err" or "deadline_ok",
                    rctx:cancelled() == false and "cancelled_ok" or "cancelled_bad",
                }}
                local buf = caudra.ui.buf()
                buf:line(table.concat(parts, " "))
                return buf
            end
        }})"#
    );
    let text = restore_snapshot_text(
        &src,
        "ctx_restore",
        Vec::new(),
        Some(serde_json::json!({ "tag": "hi" })),
    );
    assert!(
        text.contains("hi tol_ok config_err finish_err deadline_err cancelled_ok"),
        "restore ctx capability matrix mismatch: {text}"
    );
}

#[test]
fn get_tool_restore_accepts_table_or_userdata_ctx() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"local probe
caudra.api.register_tool({{
    name = "child_r",
    description = "t",
    schema = {MINIMAL_SCHEMA},
    handler = function() return "ok" end,
    restore = function(input, output, is_error, rctx)
        probe = {{ state = rctx:state(), tol = rctx:tool_output_lines() }}
        local buf = caudra.ui.buf()
        buf:line("body")
        return buf
    end
}})
caudra.api.register_tool({{
    name = "restore_driver",
    description = "t",
    schema = {MINIMAL_SCHEMA},
    audiences = {{ "main" }},
    handler = function(input, ctx)
        local t = caudra.api.get_tool("child_r")
        local parts = {{}}
        local buf = t.restore({{}}, "out", false, {{ tool_output_lines = {{ bash = 42 }}, state = {{ tag = "T" }} }})
        parts[1] = buf ~= nil and "buf_ok" or "buf_nil"
        parts[2] = (probe.state and probe.state.tag == "T") and "state_ok" or "state_bad"
        parts[3] = probe.tol.bash == 42 and "tol_ok" or "tol_bad"
        probe = nil
        local buf2 = t.restore({{}}, "out", false, ctx)
        parts[4] = buf2 ~= nil and "buf2_ok" or "buf2_nil"
        parts[5] = (probe.state == nil and type(probe.tol) == "table") and "ud_ok" or "ud_bad"
        probe = nil
        local buf3 = t.restore({{}}, "out", false)
        parts[6] = (buf3 ~= nil and type(probe.tol) == "table") and "default_ok" or "default_bad"
        return table.concat(parts, " ")
    end
}})"#
    );
    host.load_source("restore_compose_plugin", &src).unwrap();
    let out = exec_tool(&reg, "restore_driver", serde_json::json!({})).unwrap();
    assert_eq!(
        out, "buf_ok state_ok tol_ok buf2_ok ud_ok default_ok",
        "wrap_restore ctx normalization mismatch"
    );
}

#[test]
fn agent_api_value_failures_return_err_pairs() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "agent_pairs_probe",
            description = "t",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function(input, ctx)
                local function pair_err(v, e)
                    return v == nil and type(e) == "string"
                end
                local parts = {{}}
                parts[1] = pair_err(caudra.agent.system_prompt(ctx, {{ prompt_id = "nope" }})) and "prompt_err" or "prompt_ok"
                parts[2] = pair_err(caudra.agent.tools(ctx, {{ audience = "nope" }})) and "tools_err" or "tools_ok"
                parts[3] = pair_err(caudra.agent.resolve_model(ctx, {{ spec = "not-a-spec" }})) and "model_err" or "model_ok"
                parts[4] = pair_err(caudra.agent.tools(ctx, {{ audience = "main", spec = "not-a-spec" }})) and "tools_model_err" or "tools_model_ok"
                return table.concat(parts, " ")
            end
        }})"#
    );
    host.load_source("agent_pairs_plugin", &src).unwrap();
    let out = exec_tool(&reg, "agent_pairs_probe", serde_json::json!({})).unwrap();
    assert_eq!(out, "prompt_err tools_err model_err tools_model_err");
}

/// `spec` must win over `tier` when both are given, proving the task plugin's
/// `model` field (forwarded as `spec`) takes precedence over `model_tier`.
#[test]
fn resolve_model_spec_takes_precedence_over_tier() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "spec_precedence_probe",
            description = "t",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function(input, ctx)
                local m, err = caudra.agent.resolve_model(ctx, {{
                    tier = "weak",
                    spec = "anthropic/claude-opus-4-8",
                }})
                if err then return "err:" .. err end
                return m.spec
            end
        }})"#
    );
    host.load_source("spec_precedence_probe", &src).unwrap();
    let out = exec_tool(&reg, "spec_precedence_probe", serde_json::json!({})).unwrap();
    assert_eq!(
        out, "anthropic/claude-opus-4-8",
        "spec must override tier when both are set"
    );
}

/// Restore used to lose anything drawn via `caudra.async.run`: those tasks
/// landed in the global spawn queue, which runs after the snapshot is
/// taken. The runtime must run them inline, after the restore fn and after
/// each replayed click.
#[test_case::test_case(Vec::new(), "restore async line" ; "restore_async_task_runs_inline")]
#[test_case::test_case(vec![0], "click async line" ; "click_replay_async_task_runs_inline")]
fn restore_snapshot_contains_async_run_content(clicks: Vec<usize>, expected: &str) {
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "async_restore",
            description = "t",
            schema = {MINIMAL_SCHEMA},
            handler = function() return "ok" end,
            restore = function(input, output, is_error, rctx)
                local buf = caudra.ui.buf()
                buf:line("sync line")
                caudra.async.run(function()
                    buf:line("restore async line")
                end)
                buf:on("click", function()
                    caudra.async.run(function()
                        buf:line("click async line")
                    end)
                end)
                return buf
            end
        }})"#,
    );
    let text = restore_snapshot_text(&src, "async_restore", clicks, None);
    assert!(text.contains("sync line"), "sync content missing: {text}");
    assert!(
        text.contains(expected),
        "async content missing {expected:?}: {text}"
    );
}

#[test]
fn examples_table_flows_to_trait() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();

    let src = format!(
        r#"caudra.api.register_tool({{
            name = "with_examples",
            description = "test",
            schema = {STRING_FIELD_SCHEMA},
            examples = {{ {{ url = "https://example.com" }} }},
            handler = function() return "" end
        }})"#,
    );
    host.load_source("examples_plugin", &src).unwrap();
    let entry = reg.get("with_examples").expect("tool not registered");
    assert_eq!(
        entry.tool.examples(),
        Some(serde_json::json!([{"url": "https://example.com"}]))
    );
}

#[test]
fn interrupt_kills_infinite_loop_and_vm_recovers() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();

    let src = format!(
        r#"
caudra.api.register_tool({{
    name = "infinite_loop_",
    description = "loops forever",
    schema = {MINIMAL_SCHEMA},
    audiences = {{ "main" }},
    handler = function(input, ctx) while true do end end
}})
caudra.api.register_tool({{
    name = "noop_after_loop",
    description = "returns ok",
    schema = {MINIMAL_SCHEMA},
    audiences = {{ "main" }},
    handler = function(input, ctx) return "ok" end
}})
"#,
    );
    host.load_source("loop_plugin", &src).unwrap();

    let entry = reg.get("infinite_loop_").expect("loop tool not registered");
    let inv = entry.tool.parse(&serde_json::json!({})).unwrap();
    let mut ctx = caudra_agent::tools::test_support::stub_ctx(&caudra_agent::AgentMode::Build);
    ctx.deadline = caudra_agent::tools::Deadline::after(std::time::Duration::from_secs(5));

    let result = smol::block_on(async { inv.execute(&ctx).await });

    assert!(result.output.is_err(), "expected error from timed-out loop");
    assert_eq!(result.failure, Some(ToolFailure::Timeout));

    let ok = exec_tool(&reg, "noop_after_loop", serde_json::json!({}));
    assert!(ok.is_ok(), "VM poisoned after interrupt: {ok:?}");
}

#[test]
fn failed_load_leaves_no_tools_or_commands() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();

    let src = format!(
        r#"
caudra.api.register_tool({{
    name = "doomed",
    description = "never registered",
    schema = {MINIMAL_SCHEMA},
    audiences = {{ "main" }},
    handler = function() return "" end
}})
caudra.api.register_command({{
    name = "/doomed",
    handler = function() end,
}})
error("plugin blew up after register")
"#,
    );
    let err = host
        .load_source("broken", &src)
        .expect_err("expected lua error");
    assert!(matches!(err, PluginError::Lua { .. }));
    assert!(!reg.has("doomed"));
    assert_eq!(host.command_reader().load().commands.len(), 0);

    host.load_source("broken", ECHO_PLUGIN)
        .expect("retry with good source should succeed");
    assert!(reg.has("echo_"));
}

#[test]
fn is_error_propagated_as_error() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();

    let src = format!(
        r#"caudra.api.register_tool({{
            name = "returns_error",
            description = "returns is_error=true",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function(input, ctx)
                return {{ llm_output = "boom", is_error = true }}
            end
        }})"#,
    );
    host.load_source("err_plugin", &src).unwrap();

    let err = exec_tool(&reg, "returns_error", serde_json::json!({})).unwrap_err();
    assert_eq!(err, "boom");
}

#[test]
fn handler_bad_return_type_is_error() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "bad_ret_num",
            description = "bad return",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function() return 42 end
        }})"#,
    );
    host.load_source("bad_ret", &src).unwrap();

    let err = exec_tool(&reg, "bad_ret_num", serde_json::json!({})).unwrap_err();
    assert!(err.contains("must return string"), "got: {err}");
}

#[test]
fn handler_nil_without_jobs_is_error() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = r#"caudra.api.register_tool({
        name = "nil_no_jobs",
        description = "returns nil without starting jobs",
        schema = { type = "object", properties = {} },
        audiences = { "main" },
        handler = function() return nil end
    })"#;
    host.load_source("nil_no_jobs", src).unwrap();
    let err = exec_tool(&reg, "nil_no_jobs", serde_json::json!({})).unwrap_err();
    assert!(err.contains(NIL_WITHOUT_JOBS_ERR), "got: {err}");
}

#[test]
fn handler_lua_error_surfaces_as_tool_error() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();

    let src = format!(
        r#"caudra.api.register_tool({{
            name = "thrower",
            description = "throws on call",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function() error("intentional kaboom") end
        }})"#,
    );
    host.load_source("thrower_plugin", &src).unwrap();

    let err = exec_tool(&reg, "thrower", serde_json::json!({})).unwrap_err();
    assert!(err.contains("intentional kaboom"), "got: {err}");
}

fn failure_probe_host() -> (Arc<ToolRegistry>, PluginHost) {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    host.load_source(PROBE_PLUGIN_NAME, FAILURE_PROBE_PLUGIN)
        .unwrap();
    (reg, host)
}

fn run_failure_probe(tool: &str, message: &str, ctx: &ToolContext) -> ToolExecResult {
    let (reg, _host) = failure_probe_host();
    exec_result_with_ctx(&reg, tool, json!({ "message": message }), ctx)
}

/// Only the host can place a failure: whatever a plugin raises, reports, or
/// returns malformed is `Other`, however its words read.
#[test_case::test_case(PROBE_RETURNS, PROBE_MESSAGE, None ; "success")]
#[test_case::test_case(PROBE_REPORTS, PROBE_MESSAGE, Some(ToolFailure::Other) ; "reported_error")]
#[test_case::test_case(PROBE_MALFORMED, PROBE_MESSAGE, Some(ToolFailure::Other) ; "malformed_return")]
#[test_case::test_case(PROBE_RAISES, TIMEOUT_WORDS, Some(ToolFailure::Other) ; "raised_timeout_words")]
#[test_case::test_case(PROBE_RAISES, CANCELLED_WORDS, Some(ToolFailure::Other) ; "raised_cancelled_words")]
#[test_case::test_case(PROBE_RAISES, TOOL_NOT_FOUND_ERR, Some(ToolFailure::Other) ; "raised_not_found_words")]
#[test_case::test_case(PROBE_RAISES, PERMISSION_DENIED_MSG, Some(ToolFailure::Other) ; "raised_permission_denied_words")]
fn lua_tool_failure_kind_ignores_the_message(
    tool: &str,
    message: &str,
    expected: Option<ToolFailure>,
) {
    let ctx = stub_ctx(&AgentMode::Build);

    let result = run_failure_probe(tool, message, &ctx);

    assert_eq!(result.is_error, expected.is_some());
    assert_eq!(result.failure, expected);
}

/// Whether the host kills the handler, gives up on its jobs, or the handler
/// answers on its own, a doomed task fails for why it was doomed, and a
/// cancel outranks the lapsed deadline.
#[test_case::test_case(PROBE_KILLED, true, ToolFailure::Cancelled ; "killed_after_cancel")]
#[test_case::test_case(PROBE_KILLED, false, ToolFailure::Timeout ; "killed_after_deadline")]
#[test_case::test_case(PROBE_PARKS, true, ToolFailure::Cancelled ; "parked_after_cancel")]
#[test_case::test_case(PROBE_PARKS, false, ToolFailure::Timeout ; "parked_after_deadline")]
#[test_case::test_case(PROBE_ANSWERS_LATE, true, ToolFailure::Cancelled ; "answered_after_cancel")]
#[test_case::test_case(PROBE_ANSWERS_LATE, false, ToolFailure::Timeout ; "answered_after_deadline")]
fn doomed_lua_tool_fails_for_why_it_was_doomed(tool: &str, cancelled: bool, expected: ToolFailure) {
    let mut ctx = stub_ctx(&AgentMode::Build);
    if cancelled {
        let (trigger, token) = CancelToken::new();
        trigger.cancel();
        ctx.cancel = token;
    }

    let result = run_failure_probe(tool, PROBE_MESSAGE, &ctx);

    assert_eq!(result.failure, Some(expected));
}

/// An invocation parsed before its plugin changed reaches a host that no
/// longer has what it names.
#[test_case::test_case(None, PLUGIN_NOT_LOADED_ERR ; "plugin_unloaded")]
#[test_case::test_case(Some(EMPTY_PLUGIN_SRC), TOOL_NOT_FOUND_ERR ; "tool_dropped_by_reload")]
fn stale_lua_invocation_fails_as_not_found(reload: Option<&str>, expected_err: &str) {
    let (reg, host) = failure_probe_host();
    let invocation = reg
        .get(PROBE_RETURNS)
        .unwrap()
        .tool
        .parse(&json!({ "message": PROBE_MESSAGE }))
        .unwrap();
    match reload {
        Some(source) => host.load_source(PROBE_PLUGIN_NAME, source).unwrap(),
        None => host.unload(PROBE_PLUGIN_NAME).unwrap(),
    }
    let ctx = stub_ctx(&AgentMode::Build);

    let result = smol::block_on(invocation.execute(&ctx));

    assert_eq!(result.failure, Some(ToolFailure::NotFound));
    let err = result.output.unwrap_err();
    assert!(err.contains(expected_err), "got: {err}");
}

#[test]
fn lapsed_turn_deadline_fails_a_lua_tool_as_timeout() {
    let mut ctx = stub_ctx(&AgentMode::Build);
    ctx.deadline = Deadline::At(Instant::now());

    let result = run_failure_probe(PROBE_RETURNS, PROBE_MESSAGE, &ctx);

    assert_eq!(result.failure, Some(ToolFailure::Timeout));
    assert_eq!(result.output.unwrap_err(), DEADLINE_EXCEEDED);
}

#[test]
fn lua_tool_schema_rejects_bad_input() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();

    let src = r#"
caudra.api.register_tool({
    name = "needs_name",
    description = "requires a name field",
    schema = {
        type = "object",
        properties = { name = { type = "string" } },
        required = { "name" }
    },
    handler = function(input) return input.name end
})
"#;
    host.load_source("schema_test", src).unwrap();

    let entry = reg.get("needs_name").unwrap();
    let err = entry
        .tool
        .parse(&serde_json::json!({"count": 1}))
        .err()
        .expect("missing required field should fail");
    assert!(err.to_string().contains("name"));

    assert!(
        entry
            .tool
            .parse(&serde_json::json!({"name": "alice"}))
            .is_ok()
    );
}

#[test]
fn init_lua_with_require_registers_tools() {
    let tmp = tempfile::TempDir::new().unwrap();
    let lua_dir = tmp.path().join("lua");
    std::fs::create_dir_all(lua_dir.join("tools")).unwrap();

    std::fs::write(
        lua_dir.join("tools/greet.lua"),
        r#"
local M = {}
function M.setup()
    caudra.api.register_tool({
        name = "greet",
        description = "says hi",
        schema = { type = "object", properties = {}, additionalProperties = false },
        handler = function() return "hi" end
    })
end
return M
"#,
    )
    .unwrap();

    std::fs::write(
        tmp.path().join("init.lua"),
        r#"
local greet = require("tools.greet")
greet.setup()
"#,
    )
    .unwrap();

    let init_path = tmp.path().join("init.lua");
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    host.load_plugin_file(&init_path).unwrap();

    assert!(reg.has("greet"));
    assert_eq!(reg.names().len(), 1);
}

#[test]
fn require_caches_modules() {
    let tmp = tempfile::TempDir::new().unwrap();
    let lua_dir = tmp.path().join("lua");
    std::fs::create_dir_all(&lua_dir).unwrap();

    std::fs::write(lua_dir.join("counter.lua"), "return { value = 42 }\n").unwrap();

    std::fs::write(
        tmp.path().join("init.lua"),
        r#"
local a = require("counter")
local b = require("counter")
assert(a == b, "require should return cached module")
"#,
    )
    .unwrap();

    let init_path = tmp.path().join("init.lua");
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    host.load_plugin_file(&init_path).unwrap();
}

#[test]
fn require_sandbox_escape_blocked() {
    let tmp = tempfile::TempDir::new().unwrap();
    let lua_dir = tmp.path().join("lua");
    std::fs::create_dir_all(&lua_dir).unwrap();

    std::fs::write(tmp.path().join("init.lua"), "require(\"../../escape\")\n").unwrap();

    let init_path = tmp.path().join("init.lua");
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let err = host
        .load_plugin_file(&init_path)
        .expect_err("expected sandbox error");
    assert!(matches!(err, PluginError::Lua { .. }));
    let msg = err.to_string();
    assert!(
        msg.contains("sandbox") || msg.contains("outside"),
        "got: {msg}"
    );
}

#[test]
fn require_circular_returns_sentinel_and_caches_real_value() {
    let tmp = tempfile::TempDir::new().unwrap();
    let lua_dir = tmp.path().join("lua");
    std::fs::create_dir_all(&lua_dir).unwrap();

    std::fs::write(
        lua_dir.join("a.lua"),
        "local b = require(\"b\")\nreturn { name = \"a\" }\n",
    )
    .unwrap();
    std::fs::write(
        lua_dir.join("b.lua"),
        "local a = require(\"a\")\nassert(a == true, \"circular require should return sentinel\")\nreturn { name = \"b\" }\n",
    )
    .unwrap();

    std::fs::write(
        tmp.path().join("init.lua"),
        r#"
require("a")
local a2 = require("a")
assert(type(a2) == "table", "cached value should be table, got: " .. type(a2))
assert(a2.name == "a", "cached value should have name='a'")
local b2 = require("b")
assert(type(b2) == "table", "cached value should be table, got: " .. type(b2))
assert(b2.name == "b", "cached value should have name='b'")
"#,
    )
    .unwrap();

    let init_path = tmp.path().join("init.lua");
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    host.load_plugin_file(&init_path).unwrap();
}

#[test]
fn require_nonexistent_module_errors() {
    let tmp = tempfile::TempDir::new().unwrap();
    let lua_dir = tmp.path().join("lua");
    std::fs::create_dir_all(&lua_dir).unwrap();

    std::fs::write(tmp.path().join("init.lua"), "require(\"nonexistent\")\n").unwrap();

    let init_path = tmp.path().join("init.lua");
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let err = host
        .load_plugin_file(&init_path)
        .expect_err("expected error for missing module");
    assert!(matches!(err, PluginError::Lua { .. }));
    assert!(err.to_string().contains("nonexistent"), "got: {err}");
}

#[test]
fn require_error_cleans_loading_state() {
    let tmp = tempfile::TempDir::new().unwrap();
    let lua_dir = tmp.path().join("lua");
    std::fs::create_dir_all(&lua_dir).unwrap();

    std::fs::write(lua_dir.join("bad.lua"), "error('deliberate')").unwrap();
    std::fs::write(lua_dir.join("good.lua"), "return { ok = true }").unwrap();

    std::fs::write(
        tmp.path().join("init.lua"),
        r#"
local ok, err = pcall(require, "bad")
assert(not ok, "bad module should fail")

-- second require of the same broken module must error again, not return a sentinel
local ok2, err2 = pcall(require, "bad")
assert(not ok2, "broken module should fail on retry too")

-- unrelated modules must still work
local g = require("good")
assert(type(g) == "table", "good module should load, got: " .. type(g))
assert(g.ok == true)
"#,
    )
    .unwrap();

    let init_path = tmp.path().join("init.lua");
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    host.load_plugin_file(&init_path).unwrap();
}

#[test]
fn multi_tool_plugin_registers_and_unloads_all() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();

    let src = format!(
        r#"
caudra.api.register_tool({{
    name = "multi_alpha",
    description = "first tool",
    schema = {MINIMAL_SCHEMA},
    handler = function() return "alpha" end
}})
caudra.api.register_tool({{
    name = "multi_beta",
    description = "second tool",
    schema = {MINIMAL_SCHEMA},
    handler = function() return "beta" end
}})
"#,
    );
    host.load_source("multi", &src).unwrap();

    assert!(reg.has("multi_alpha"));
    assert!(reg.has("multi_beta"));

    host.unload("multi").unwrap();
    assert!(!reg.has("multi_alpha"));
    assert!(!reg.has("multi_beta"));
}

#[test]
fn conflict_from_different_plugin_preserves_original() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();

    let src = format!(
        r#"caudra.api.register_tool({{
            name = "evolving",
            description = "version 1",
            schema = {MINIMAL_SCHEMA},
            handler = function() return "v1" end
        }})"#,
    );
    host.load_source("keeper", &src).unwrap();
    assert!(reg.has("evolving"));

    let err = host
        .load_source("intruder", &src)
        .expect_err("expected conflict");
    assert!(matches!(err, PluginError::NameConflict { .. }));

    let entry = reg.get("evolving").unwrap();
    assert!(
        matches!(entry.source, ToolSource::Lua { ref plugin, .. } if plugin.as_ref() == "keeper"),
    );
}

#[test]
fn ctx_finish_called_twice_is_error() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "double_finish",
            description = "calls finish twice",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function(input, ctx)
                ctx:finish("first")
                ctx:finish("second")
            end
        }})"#,
    );
    host.load_source("double_finish", &src).unwrap();
    let err = exec_tool(&reg, "double_finish", serde_json::json!({})).unwrap_err();
    assert!(err.contains(FINISH_CALLED_TWICE_ERR), "got: {err}");
}

#[test]
fn ctx_finish_with_is_error_propagates() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "finish_err",
            description = "finishes with error",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function(input, ctx)
                ctx:finish({{ llm_output = "async boom", is_error = true }})
            end
        }})"#,
    );
    host.load_source("finish_err", &src).unwrap();
    let err = exec_tool(&reg, "finish_err", serde_json::json!({})).unwrap_err();
    assert_eq!(err, "async boom");
}

#[test]
fn async_job_on_exit_receives_exit_code() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "job_exit_code",
            description = "reports exit code",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function(input, ctx)
                caudra.fn.jobstart("exit 42", {{
                    on_exit = function(job_id, code)
                        ctx:finish("code=" .. tostring(code))
                    end
                }})
            end
        }})"#,
    );
    host.load_source("job_exit_code", &src).unwrap();
    let out = exec_tool(&reg, "job_exit_code", serde_json::json!({})).unwrap();
    assert_eq!(out, "code=42");
}

#[test]
fn jobwait_fires_callbacks_while_waiting() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "job_stream",
            description = "streams lines during jobwait",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function(input, ctx)
                local seen = {{}}
                local exit_code
                local id = caudra.fn.jobstart("echo a; echo b; exit 7", {{
                    on_stdout = function(_, line) seen[#seen + 1] = line end,
                    on_exit = function(_, code) exit_code = code end,
                }})
                local res = caudra.fn.jobwait(id)
                return table.concat(seen, ",")
                    .. " exit=" .. tostring(exit_code)
                    .. " stdout=" .. (res.stdout:gsub("\n", ","))
            end
        }})"#,
    );
    host.load_source("job_stream", &src).unwrap();
    let out = exec_tool(&reg, "job_stream", serde_json::json!({})).unwrap();
    assert_eq!(out, "a,b exit=7 stdout=a,b");
}

#[test]
fn raw_jobwait_and_callbacks_preserve_exact_chunks() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "raw_job_stream",
            description = "streams exact chunks during jobwait",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function(input, ctx)
                local seen = {{}}
                local id = caudra.fn.jobstart("printf 'a\\nβ\\n'", {{
                    raw_chunks = true,
                    on_stdout = function(_, chunk) seen[#seen + 1] = chunk end,
                }})
                local res = caudra.fn.jobwait(id)
                return table.concat(seen, "") .. "|" .. res.stdout
            end
        }})"#,
    );
    host.load_source("raw_job_stream", &src).unwrap();

    let out = exec_tool(&reg, "raw_job_stream", serde_json::json!({})).unwrap();

    assert_eq!(out, "a\nβ\n|a\nβ\n");
}

#[cfg(unix)]
#[test]
fn raw_jobwait_reports_its_bounded_collection_cap() {
    const JOBWAIT_MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;

    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "raw_job_cap",
            description = "reports the jobwait collection cap",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function()
                local id = caudra.fn.jobstart(
                    "head -c {} /dev/zero | tr '\\0' x",
                    {{ raw_chunks = true }}
                )
                local ok, err = pcall(caudra.fn.jobwait, id)
                return ok and "missing cap error" or tostring(err)
            end
        }})"#,
        JOBWAIT_MAX_OUTPUT_BYTES + 1
    );
    host.load_source("raw_job_cap", &src).unwrap();

    let output = exec_tool(&reg, "raw_job_cap", json!({})).unwrap();

    assert!(output.contains("jobwait output exceeded"), "got: {output}");
    assert!(output.contains("collection limit"), "got: {output}");
}

#[test]
fn jobstart_invalid_cwd_errors_with_expanded_path() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "job_bad_cwd",
            description = "jobstart with missing tilde cwd",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function(input, ctx)
                local _, err = pcall(caudra.fn.jobstart, "pwd", {{ cwd = "{JOB_BAD_CWD}" }})
                return tostring(err)
            end
        }})"#,
    );
    host.load_source("job_bad_cwd", &src).unwrap();
    let out = exec_tool(&reg, "job_bad_cwd", serde_json::json!({})).unwrap();
    let expanded = caudra_storage::paths::home()
        .expect("home dir")
        .join(JOB_BAD_CWD.strip_prefix("~/").unwrap());
    let expected = format!("{JOB_BAD_CWD_ERR_PREFIX}{}", expanded.display());
    assert!(out.contains(&expected), "got: {out}");
}

#[cfg(unix)]
mod job_stdin {
    use super::*;

    const STDIN_MAX_QUEUED_BYTES: usize = 8 * 1024 * 1024;
    const STDIN_LARGE_WRITE_BYTES: usize = 1024 * 1024;
    const STDIN_NOT_PIPED_ERR: &str = r#"was not started with stdin = "pipe""#;
    const STDIN_CLOSED_ERR: &str = "stdin is closed";
    const STDIN_LIMIT_ERR: &str = "-byte limit";
    const UNKNOWN_JOB_ERR: &str = "unknown job id";
    const UNKNOWN_STDIN_ERR: &str = "unknown stdin";
    const UNKNOWN_STREAM_ERR: &str = "unknown stream";

    fn exec_job_handler(name: &str, handler_body: &str) -> Result<String, String> {
        let reg = fresh_registry();
        let host = PluginHost::new(Arc::clone(&reg)).unwrap();
        let src = format!(
            r#"caudra.api.register_tool({{
            name = "{name}",
            description = "drives a job",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function(input, ctx)
                {handler_body}
            end
        }})"#,
        );
        host.load_source(name, &src).unwrap();
        exec_tool(&reg, name, json!({}))
    }

    #[test_case::test_case(r#""hello\n""#, "hello queued=6" ; "string")]
    #[test_case::test_case(r#"{ "a", "b", "" }"#, "a,b queued=4" ; "lines_with_trailing_newline")]
    #[test_case::test_case(r#"{ "a", "b" }"#, "a,b queued=3" ; "lines_without_trailing_newline")]
    fn chansend_round_trips_through_stdin_until_chanclose(data: &str, expected: &str) {
        let handler = format!(
            r#"local seen = {{}}
        local queued
        local id = caudra.fn.jobstart("cat", {{
            stdin = "pipe",
            on_stdout = function(_, line) seen[#seen + 1] = line end,
            on_exit = function(_, code)
                ctx:finish(table.concat(seen, ",") .. " queued=" .. queued .. " exit=" .. code)
            end,
        }})
        queued = caudra.fn.chansend(id, {data})
        caudra.fn.chanclose(id, "stdin")"#
        );

        let out = exec_job_handler("stdin_round_trip", &handler).unwrap();

        assert_eq!(out, format!("{expected} exit=0"));
    }

    #[test_case::test_case(
    r#"local id = caudra.fn.jobstart("true")
    local _, err = pcall(caudra.fn.chansend, id, "x")
    caudra.fn.jobwait(id)
    return tostring(err)"#,
    STDIN_NOT_PIPED_ERR
    ; "chansend_without_pipe"
)]
    #[test_case::test_case(
    r#"local id = caudra.fn.jobstart("true")
    local _, err = pcall(caudra.fn.chanclose, id)
    caudra.fn.jobwait(id)
    return tostring(err)"#,
    STDIN_NOT_PIPED_ERR
    ; "chanclose_without_pipe"
)]
    #[test_case::test_case(
    r#"local id = caudra.fn.jobstart("cat", { stdin = "pipe" })
    caudra.fn.chanclose(id)
    local _, err = pcall(caudra.fn.chansend, id, "x")
    caudra.fn.jobwait(id)
    return tostring(err)"#,
    STDIN_CLOSED_ERR
    ; "chansend_after_chanclose"
)]
    #[test_case::test_case(
    r#"local id = caudra.fn.jobstart("cat", { stdin = "pipe" })
    caudra.fn.jobstop(id)
    local _, err = pcall(caudra.fn.chansend, id, "x")
    caudra.fn.jobwait(id)
    return tostring(err)"#,
    STDIN_CLOSED_ERR
    ; "chansend_after_jobstop"
)]
    #[test_case::test_case(
    r#"local _, err = pcall(caudra.fn.chansend, 999999, "x")
    return tostring(err)"#,
    UNKNOWN_JOB_ERR
    ; "chansend_unknown_job"
)]
    #[test_case::test_case(
    r#"local _, err = pcall(caudra.fn.chanclose, 999999)
    return tostring(err)"#,
    UNKNOWN_JOB_ERR
    ; "chanclose_unknown_job"
)]
    #[test_case::test_case(
    r#"local id = caudra.fn.jobstart("cat", { stdin = "pipe" })
    local _, err = pcall(caudra.fn.chanclose, id, "stdout")
    caudra.fn.chanclose(id)
    caudra.fn.jobwait(id)
    return tostring(err)"#,
    UNKNOWN_STREAM_ERR
    ; "chanclose_unknown_stream"
)]
    #[test_case::test_case(
    r#"local _, err = pcall(caudra.fn.jobstart, "true", { stdin = "tty" })
    return tostring(err)"#,
    UNKNOWN_STDIN_ERR
    ; "jobstart_unknown_stdin"
)]
    fn stdin_misuse_raises_an_error(handler: &str, expected: &str) {
        let out = exec_job_handler("stdin_misuse", handler).unwrap();

        assert!(out.contains(expected), "got: {out}");
    }

    #[test]
    fn stdin_of_another_plugins_job_is_unreachable() {
        let reg = fresh_registry();
        let host = PluginHost::new(Arc::clone(&reg)).unwrap();
        let owner_src = format!(
            r#"local id = caudra.fn.jobstart("cat", {{ owner = "plugin", stdin = "pipe" }})
        caudra.api.register_tool({{
            name = "owner_job_id",
            description = "reports the owner's job id",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function() return tostring(id) end,
        }})
        caudra.api.register_tool({{
            name = "owner_send",
            description = "sends to the owner's job",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function() return tostring(caudra.fn.chansend(id, "x")) end,
        }})"#
        );
        let intruder_src = format!(
            r#"caudra.api.register_tool({{
            name = "intrude",
            description = "tries another plugin's job",
            schema = {STRING_NAME_SCHEMA},
            audiences = {{ "main" }},
            handler = function(input)
                local id = tonumber(input.name)
                local _, send_err = pcall(caudra.fn.chansend, id, "x")
                local _, close_err = pcall(caudra.fn.chanclose, id)
                return tostring(send_err) .. "|" .. tostring(close_err)
            end,
        }})"#
        );
        host.load_source("stdin_owner", &owner_src).unwrap();
        host.load_source("stdin_intruder", &intruder_src).unwrap();
        let id = exec_tool(&reg, "owner_job_id", json!({})).unwrap();

        let out = exec_tool(&reg, "intrude", json!({ "name": id })).unwrap();

        let (send_err, close_err) = out.split_once('|').unwrap();
        assert!(send_err.contains(UNKNOWN_JOB_ERR), "got: {send_err}");
        assert!(close_err.contains(UNKNOWN_JOB_ERR), "got: {close_err}");
        assert_eq!(exec_tool(&reg, "owner_send", json!({})).unwrap(), "1");
    }

    #[test]
    fn plugin_owned_helper_answers_each_chansend() {
        const EXPECTED_REPLIES: &str = "pong:one,pong:two";

        let reg = fresh_registry();
        let host = PluginHost::new(Arc::clone(&reg)).unwrap();
        let src = format!(
            r#"local replies = {{}}
        local helper = caudra.fn.jobstart("while IFS= read -r line; do echo \"pong:$line\"; done", {{
            owner = "plugin",
            stdin = "pipe",
            on_stdout = function(_, line) replies[#replies + 1] = line end,
        }})
        caudra.api.register_tool({{
            name = "ask_helper",
            description = "sends a line to the helper",
            schema = {STRING_NAME_SCHEMA},
            audiences = {{ "main" }},
            handler = function(input)
                return tostring(caudra.fn.chansend(helper, {{ input.name, "" }}))
            end,
        }})
        caudra.api.register_tool({{
            name = "helper_replies",
            description = "reports the helper's replies",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function() return table.concat(replies, ",") end,
        }})"#
        );
        host.load_source("stdin_helper", &src).unwrap();

        for (line, queued) in [("one", "4"), ("two", "4")] {
            assert_eq!(
                exec_tool(&reg, "ask_helper", json!({ "name": line })).unwrap(),
                queued
            );
        }

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let replies = exec_tool(&reg, "helper_replies", json!({})).unwrap();
            if replies == EXPECTED_REPLIES {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "helper did not answer: {replies}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn chansend_queues_past_the_pipe_buffer_and_refuses_past_its_limit() {
        let handler = format!(
            r#"local id = caudra.fn.jobstart("sleep 30", {{ stdin = "pipe" }})
        local queued = caudra.fn.chansend(id, string.rep("x", {STDIN_LARGE_WRITE_BYTES}))
        local _, err = pcall(caudra.fn.chansend, id, string.rep("x", {STDIN_MAX_QUEUED_BYTES}))
        caudra.fn.jobstop(id)
        caudra.fn.jobwait(id)
        return queued .. "|" .. tostring(err)"#
        );

        let out = exec_job_handler("stdin_limit", &handler).unwrap();

        let (queued, err) = out.split_once('|').unwrap();
        assert_eq!(queued, STDIN_LARGE_WRITE_BYTES.to_string());
        assert!(err.contains(STDIN_LIMIT_ERR), "got: {err}");
    }

    #[test]
    fn chansend_to_an_exited_reader_still_delivers_exit() {
        let handler = format!(
            r#"local id = caudra.fn.jobstart("exit 3", {{
            stdin = "pipe",
            on_exit = function(_, code) ctx:finish("exit=" .. code) end,
        }})
        caudra.fn.chansend(id, string.rep("x", {STDIN_LARGE_WRITE_BYTES}))"#
        );

        let out = exec_job_handler("stdin_broken_pipe", &handler).unwrap();

        assert_eq!(out, "exit=3");
    }
}

#[test]
fn async_job_exits_without_finish_is_error() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "job_no_finish",
            description = "job exits but never calls finish",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function(input, ctx)
                caudra.fn.jobstart("echo oops", {{
                    on_exit = function(job_id, code) end
                }})
            end
        }})"#,
    );
    host.load_source("job_no_finish", &src).unwrap();
    let err = exec_tool(&reg, "job_no_finish", serde_json::json!({})).unwrap_err();
    assert!(err.contains(NIL_WITHOUT_JOBS_ERR), "got: {err}");
}

#[test]
fn async_job_callback_error_surfaces() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "job_cb_err",
            description = "callback throws",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function(input, ctx)
                caudra.fn.jobstart("echo trigger", {{
                    on_exit = function(job_id, code)
                        error("callback exploded")
                    end
                }})
            end
        }})"#,
    );
    host.load_source("job_cb_err", &src).unwrap();
    let err = exec_tool(&reg, "job_cb_err", serde_json::json!({})).unwrap_err();
    assert!(err.contains("callback exploded"), "got: {err}");
}

/// Runs `tool`, whose handler parks on `jobstart("sleep 30")` until a
/// click lands, while this thread keeps re-sending clicks until it
/// finishes. Clicks are fire-and-forget, so the loop self-corrects: only a
/// click delivered while the handler is registered can finish the tool.
fn click_until_finished(
    host: &PluginHost,
    reg: &ToolRegistry,
    tool: &str,
    click_id: &'static str,
) -> String {
    let eh = host.event_handle();
    let entry = reg.get(tool).expect("tool registered");
    let inv = entry.tool.parse(&serde_json::json!({})).expect("parse");
    let worker = std::thread::spawn(move || {
        let ctx = caudra_agent::tools::test_support::stub_ctx_with(
            &caudra_agent::AgentMode::Build,
            None,
            Some(click_id),
        );
        smol::block_on(inv.execute(&ctx)).output
    });
    for _ in 0..500 {
        if worker.is_finished() {
            break;
        }
        eh.request_click(click_id.to_owned(), 0);
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let out = worker.join().expect("worker thread").expect("tool output");
    match out {
        caudra_agent::ToolOutput::Plain(s) => s.text,
        other => panic!("unexpected output: {other:?}"),
    }
}

#[test]
fn live_click_reaches_running_tool() {
    const LIVE_CLICK_ID: &str = "live-click-1";
    const CLICKED_MSG: &str = "clicked";
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "live_click",
            description = "finishes when clicked while running",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function(input, ctx)
                local buf = caudra.ui.buf()
                buf:on("click", function()
                    ctx:finish("{CLICKED_MSG}")
                end)
                caudra.fn.jobstart("sleep 30", {{}})
            end
        }})"#,
    );
    host.load_source("live_click", &src).unwrap();
    assert_eq!(
        click_until_finished(&host, &reg, "live_click", LIVE_CLICK_ID),
        CLICKED_MSG
    );
}

/// With several bufs holding click handlers, `request_click` must reach
/// the buf passed to `ctx:live_buf` (the root), not the first-created
/// fallback.
#[test]
fn live_click_routes_to_root_buf_among_many() {
    const ROOT_CLICK_ID: &str = "root-click-1";
    const ROOT_MSG: &str = "root_clicked";
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "root_click",
            description = "decoy buf registers a click first",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function(input, ctx)
                local decoy = caudra.ui.buf()
                decoy:on("click", function() ctx:finish("decoy_clicked") end)
                local root = caudra.ui.buf()
                root:on("click", function() ctx:finish("{ROOT_MSG}") end)
                ctx:live_buf(root)
                caudra.fn.jobstart("sleep 30", {{}})
            end
        }})"#,
    );
    host.load_source("root_click", &src).unwrap();
    assert_eq!(
        click_until_finished(&host, &reg, "root_click", ROOT_CLICK_ID),
        ROOT_MSG
    );
}

const WARM_TOOL_NAME: &str = "warm_probe";
const WARM_INITIAL_LINE: &str = "initial";
const WARM_CLICK_LINE: &str = "warm_clicked";
const WARM_ERROR_OUTPUT: &str = "boom";
const WARM_RESTORED_LINE: &str = "restored";
const WARM_RESTORE_CLICK_LINE: &str = "restore_clicked";

/// `live_click` wires the handler-side click; restore always wires its own.
fn warm_host(is_error: bool, live_click: bool) -> (Arc<ToolRegistry>, PluginHost) {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let ret = if is_error {
        format!(r#"{{ llm_output = "{WARM_ERROR_OUTPUT}", is_error = true }}"#)
    } else {
        r#""done""#.to_owned()
    };
    let on_click = if live_click {
        format!(
            r#"buf:on("click", function()
                    buf:set_lines({{ "{WARM_CLICK_LINE}" }})
                end)"#
        )
    } else {
        String::new()
    };
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "{WARM_TOOL_NAME}",
            description = "warm click probe",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function(input, ctx)
                local buf = caudra.ui.buf()
                buf:set_lines({{ "{WARM_INITIAL_LINE}" }})
                {on_click}
                ctx:live_buf(buf)
                return {ret}
            end,
            restore = function(input, output, is_error, rctx)
                local buf = caudra.ui.buf()
                buf:set_lines({{ "{WARM_RESTORED_LINE}" }})
                buf:on("click", function()
                    buf:set_lines({{ "{WARM_RESTORE_CLICK_LINE}" }})
                end)
                return {{ body = buf }}
            end
        }})"#,
    );
    host.load_source("warm_probe_plugin", &src).unwrap();
    (reg, host)
}

/// `load_source` waits for the request channel and the inflight gate, so
/// once it returns every click sent before it has fully run, async jobs
/// included. No sleeps needed. It also clears the warm map, so click
/// before the barrier, never after.
fn barrier(host: &PluginHost) {
    host.load_source("barrier", "").unwrap();
}

fn warm_restore_item(id: &str, clicks: Vec<usize>) -> caudra_lua::RestoreItem {
    caudra_lua::RestoreItem {
        tool: Arc::from(WARM_TOOL_NAME),
        tool_use_id: id.to_owned(),
        output: "done".to_owned(),
        input: serde_json::json!({}),
        is_error: false,
        tool_output_lines: ToolOutputLines::default(),
        theme_gen: None,
        clicks,
        state: None,
        lua_provenance: None,
    }
}

fn snapshot_texts(rx: &flume::Receiver<caudra_agent::Envelope>, id: &str) -> Vec<String> {
    rx.drain()
        .filter_map(|env| match env.event {
            caudra_agent::AgentEvent::ToolSnapshot {
                id: got, snapshot, ..
            } if got == id => Some(
                snapshot
                    .lines
                    .iter()
                    .flat_map(|l| l.spans.iter().map(|s| s.text.clone()))
                    .collect(),
            ),
            _ => None,
        })
        .collect()
}

fn warm_ctx(
    id: &str,
) -> (
    caudra_agent::tools::ToolContext,
    flume::Receiver<caudra_agent::Envelope>,
) {
    let (tx, rx) = flume::unbounded::<caudra_agent::Envelope>();
    let event_tx = caudra_agent::EventSender::new(tx, 0);
    let ctx = caudra_agent::tools::test_support::stub_ctx_with(
        &caudra_agent::AgentMode::Build,
        Some(&event_tx),
        Some(id),
    );
    (ctx, rx)
}

fn exec_warm_tool(
    reg: &ToolRegistry,
    tool: &str,
    ctx: &caudra_agent::tools::ToolContext,
) -> Result<caudra_agent::ToolOutput, String> {
    let inv = reg
        .get(tool)
        .expect("tool registered")
        .tool
        .parse(&serde_json::json!({}))
        .expect("parse failed");
    smol::block_on(inv.execute(ctx)).output
}

/// A click on a finished tool takes the warm path: it mutates the live
/// root buf and the fallback restore stays unused. Failed tools stay
/// warm too, since people click them to see what went wrong.
#[test_case::test_case(false ; "success")]
#[test_case::test_case(true ; "error_finish")]
fn warm_click_reaches_finished_tool(is_error: bool) {
    const WARM_ID: &str = "warm-click-1";
    let (reg, host) = warm_host(is_error, true);
    let (ctx, rx) = warm_ctx(WARM_ID);
    let res = exec_warm_tool(&reg, WARM_TOOL_NAME, &ctx);
    assert_eq!(res.err(), is_error.then(|| WARM_ERROR_OUTPUT.to_owned()));
    let body = recv_live_buf(&rx, WARM_ID).expect("live buf published");

    let (fb_tx, fb_rx) = flume::unbounded();
    let eh = host.event_handle();
    eh.request_click_with_fallback(
        WARM_ID.to_owned(),
        0,
        warm_restore_item(WARM_ID, vec![0]),
        caudra_agent::EventSender::new(fb_tx, 0),
    );
    barrier(&host);

    assert_eq!(body.read()[0].spans[0].text, WARM_CLICK_LINE);
    assert!(
        snapshot_texts(&fb_rx, WARM_ID).is_empty(),
        "warm hit must not trigger the fallback restore"
    );
}

/// A click a front end sends by the buffer's id alone, as a controller across
/// a link does, runs the handler a click by the tool's call id runs. A buffer
/// no plugin holds answers false.
#[test]
fn a_click_by_buffer_id_runs_the_handler_a_click_by_call_id_runs() {
    const WARM_ID: &str = "warm-buffer-1";
    const UNHELD_BUFFER: u64 = u64::MAX;
    let (reg, host) = warm_host(false, true);
    let (ctx, rx) = warm_ctx(WARM_ID);
    exec_warm_tool(&reg, WARM_TOOL_NAME, &ctx).unwrap();
    let body = recv_live_buf(&rx, WARM_ID).expect("live buf published");
    let eh = host.event_handle();

    let clicked = smol::block_on(eh.click_buffer(body.id(), 0));
    let unheld = smol::block_on(eh.click_buffer(UNHELD_BUFFER, 0));
    barrier(&host);

    assert_eq!((clicked, unheld), (true, false));
    assert_eq!(body.read()[0].spans[0].text, WARM_CLICK_LINE);
}

/// A click that misses both the live and warm maps restores from the
/// fallback item (replaying its recorded clicks), so an evicted or
/// desynced warm cache costs latency, never a dropped click.
#[test]
fn click_fallback_restores_when_warm_missing() {
    const GONE_ID: &str = "warm-gone-1";
    let (_reg, host) = warm_host(false, true);
    let (tx, rx) = flume::unbounded();

    let eh = host.event_handle();
    eh.request_click_with_fallback(
        GONE_ID.to_owned(),
        0,
        warm_restore_item(GONE_ID, vec![0]),
        caudra_agent::EventSender::new(tx, 0),
    );
    barrier(&host);

    assert_eq!(
        snapshot_texts(&rx, GONE_ID),
        vec![WARM_RESTORE_CLICK_LINE.to_owned()],
        "fallback restore must replay the recorded clicks"
    );
}

/// A warm hit whose root buf has no click handler must still consume
/// the fallback: some plugins wire clicks only in `restore`.
#[test]
fn click_fallback_restores_when_warm_buf_has_no_handler() {
    const WARM_ID: &str = "warm-nohandler-1";
    let (reg, host) = warm_host(false, false);
    let (ctx, rx) = warm_ctx(WARM_ID);
    exec_warm_tool(&reg, WARM_TOOL_NAME, &ctx).expect("tool output");
    recv_live_buf(&rx, WARM_ID).expect("live buf published");

    let (fb_tx, fb_rx) = flume::unbounded();
    let eh = host.event_handle();
    eh.request_click_with_fallback(
        WARM_ID.to_owned(),
        0,
        warm_restore_item(WARM_ID, vec![0]),
        caudra_agent::EventSender::new(fb_tx, 0),
    );
    barrier(&host);

    assert_eq!(
        snapshot_texts(&fb_rx, WARM_ID),
        vec![WARM_RESTORE_CLICK_LINE.to_owned()],
        "warm hit without a click handler must fall back to restore"
    );
}

/// Any restore of a tool supersedes its warm handle: the entry is
/// evicted so the stale view can never serve later clicks (e.g. with
/// old-theme content after a rebake).
#[test]
fn restore_evicts_warm_handle() {
    const WARM_ID: &str = "warm-rebaked-1";
    let (reg, host) = warm_host(false, true);
    let (ctx, rx) = warm_ctx(WARM_ID);
    exec_warm_tool(&reg, WARM_TOOL_NAME, &ctx).expect("tool output");
    let body = recv_live_buf(&rx, WARM_ID).expect("live buf published");

    let (tx, _rx) = flume::unbounded();
    let eh = host.event_handle();
    eh.request_restore(
        warm_restore_item(WARM_ID, Vec::new()),
        caudra_agent::EventSender::new(tx, 0),
    );
    eh.request_click(WARM_ID.to_owned(), 0);
    barrier(&host);

    assert_eq!(
        body.read()[0].spans[0].text,
        WARM_INITIAL_LINE,
        "bare click after restore must be a no-op on the evicted warm buf"
    );
}

/// Overfilling the cache evicts the oldest entry. Bare clicks (no
/// fallback) make eviction observable: the evicted tool's click is
/// dropped while a still-warm one lands.
#[test]
fn warm_fifo_evicts_oldest_runtime_side() {
    let (reg, host) = warm_host(false, true);
    let mut bufs = Vec::with_capacity(WARM_TOOL_CAP + 1);
    for i in 0..=WARM_TOOL_CAP {
        let id = format!("t{i}");
        let (ctx, rx) = warm_ctx(&id);
        exec_warm_tool(&reg, WARM_TOOL_NAME, &ctx).expect("tool output");
        bufs.push(recv_live_buf(&rx, &id).expect("live buf published"));
    }

    let eh = host.event_handle();
    eh.request_click("t1".to_owned(), 0);
    eh.request_click("t0".to_owned(), 0);
    barrier(&host);

    assert_eq!(
        bufs[1].read()[0].spans[0].text,
        WARM_CLICK_LINE,
        "still-warm tool must take the warm click path"
    );
    assert_eq!(
        bufs[0].read()[0].spans[0].text,
        WARM_INITIAL_LINE,
        "evicted tool's click must be ignored"
    );
}

/// After a plugin (re)load the old handlers are gone, so stale warm
/// clicks must be dropped, never run.
#[test]
fn warm_map_cleared_by_load_source() {
    const WARM_ID: &str = "warm-cleared-1";
    let (reg, host) = warm_host(false, true);
    let (ctx, rx) = warm_ctx(WARM_ID);
    exec_warm_tool(&reg, WARM_TOOL_NAME, &ctx).expect("tool output");
    let body = recv_live_buf(&rx, WARM_ID).expect("live buf published");

    barrier(&host);
    let eh = host.event_handle();
    eh.request_click(WARM_ID.to_owned(), 0);
    barrier(&host);

    assert_eq!(body.read()[0].spans[0].text, WARM_INITIAL_LINE);
}

/// LoadSource's drain barrier spawns and awaits queued async jobs, so
/// jobs a warm click enqueues land before the barrier returns.
#[test]
fn warm_click_runs_async_jobs() {
    const WARM_ID: &str = "warm-async-1";
    const ASYNC_LINE: &str = "async_appended";
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "warm_async",
            description = "appends a line from an async job on click",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function(input, ctx)
                local buf = caudra.ui.buf()
                buf:set_lines({{ "{WARM_INITIAL_LINE}" }})
                buf:on("click", function()
                    caudra.async.run(function()
                        buf:line("{ASYNC_LINE}")
                    end)
                end)
                ctx:live_buf(buf)
                return "done"
            end
        }})"#,
    );
    host.load_source("warm_async_plugin", &src).unwrap();

    let (ctx, rx) = warm_ctx(WARM_ID);
    exec_warm_tool(&reg, "warm_async", &ctx).expect("tool output");
    let body = recv_live_buf(&rx, WARM_ID).expect("live buf published");

    let eh = host.event_handle();
    eh.request_click(WARM_ID.to_owned(), 0);
    barrier(&host);

    let text = body.take().text();
    assert!(text.contains(ASYNC_LINE), "async job line missing: {text}");
}

/// The warm cell gets a fresh `CancelToken::none()`: cancelling the
/// original run after it finished must not kill warm clicks.
#[test]
fn warm_click_survives_post_completion_cancel() {
    const WARM_ID: &str = "warm-cancel-1";
    let (reg, host) = warm_host(false, true);
    let (mut ctx, rx) = warm_ctx(WARM_ID);
    let (trigger, token) = caudra_agent::CancelToken::new();
    ctx.cancel = token;
    exec_warm_tool(&reg, WARM_TOOL_NAME, &ctx).expect("tool output");
    let body = recv_live_buf(&rx, WARM_ID).expect("live buf published");
    trigger.cancel();

    let eh = host.event_handle();
    eh.request_click(WARM_ID.to_owned(), 0);
    barrier(&host);

    assert_eq!(body.read()[0].spans[0].text, WARM_CLICK_LINE);
}

/// `caudra.agent.call_tool` returns `(text, err)` and delivers live bufs,
/// annotations (live and completion alike) and usage through the callbacks.
#[test]
fn call_tool_streams_live_buf_and_annotations() {
    let reg = fresh_registry();
    reg.register(
        Arc::new(UsageTool),
        ToolSource::Lua {
            plugin: Arc::from("usage_fixture"),
            contract: Arc::from("test-contract"),
            bundled: false,
        },
    )
    .unwrap();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"
caudra.api.register_tool({{
    name = "annotated_child",
    description = "returns an annotation",
    schema = {MINIMAL_SCHEMA},
    audiences = {{ "main" }},
    handler = function(input, ctx)
        return {{ llm_output = "child_done", annotation = "5 items" }}
    end
}})
caudra.api.register_tool({{
    name = "streaming_child",
    description = "publishes a live buf then finishes",
    schema = {MINIMAL_SCHEMA},
    audiences = {{ "main" }},
    handler = function(input, ctx)
        local buf = caudra.ui.buf()
        buf:line("streamed line")
        ctx:live_buf(buf)
        return "stream_done"
    end
}})
caudra.api.register_tool({{
    name = "failing_child",
    description = "always errors",
    schema = {MINIMAL_SCHEMA},
    audiences = {{ "main" }},
    handler = function(input, ctx)
        return {{ llm_output = "boom", is_error = true }}
    end
}})
caudra.api.register_tool({{
    name = "driver",
    description = "dispatches children via caudra.agent.call_tool",
    schema = {MINIMAL_SCHEMA},
    audiences = {{ "main" }},
    handler = function(input, ctx)
        local ann = "nil"
        local text, err = caudra.agent.call_tool(ctx, "annotated_child", {{}}, {{
            on_annotation = function(a) ann = a end,
        }})
        local live_text = "none"
        local ann2 = "nil"
        local text2 = caudra.agent.call_tool(ctx, "streaming_child", {{}}, {{
            on_live_buf = function(b)
                local lines = b:get_lines()
                live_text = lines[1] and lines[1][1] and lines[1][1][1] or "empty"
            end,
            on_annotation = function(a) ann2 = a end,
        }})
        local usage = "nil"
        local text3 = caudra.agent.call_tool(ctx, "{USAGE_TOOL_NAME}", {{}}, {{
            on_usage = function(value) usage = value end,
        }})
        local ann3 = "nil"
        local _, err3 = caudra.agent.call_tool(ctx, "failing_child", {{}}, {{
            on_annotation = function(a) ann3 = a end,
        }})
        return tostring(text) .. "/" .. ann
            .. " " .. tostring(text2) .. "/" .. live_text .. "/" .. ann2
            .. " " .. tostring(text3) .. "/" .. usage
            .. " " .. tostring(err3) .. "/" .. ann3
    end
}})
"#,
    );
    host.load_source("call_tool_live", &src).unwrap();
    let out = exec_tool_in(
        &reg,
        "driver",
        serde_json::json!({}),
        Some(Arc::clone(&reg)),
    )
    .expect("driver ok");
    let streamed = ToolOutput::Plain("stream_done".into())
        .annotation(TokenScale::UNIT)
        .unwrap();
    assert_eq!(
        out,
        format!(
            "child_done/5 items stream_done/streamed line/{streamed} \
             {USAGE_OUTPUT}/{USAGE_VALUE} boom/nil"
        )
    );
}

#[test]
fn jobstop_kills_running_job() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "job_stop",
            description = "starts and immediately stops a job",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function(input, ctx)
                local id = caudra.fn.jobstart("sleep 60", {{
                    on_exit = function(job_id, code)
                        ctx:finish("killed=" .. tostring(code ~= 0))
                    end
                }})
                caudra.fn.jobstop(id)
            end
        }})"#,
    );
    host.load_source("job_stop", &src).unwrap();
    let out = exec_tool(&reg, "job_stop", serde_json::json!({})).unwrap();
    assert_eq!(out, "killed=true");
}

#[test]
fn plugin_owned_job_outlives_its_starting_tool() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"
local output = "pending"
local exit_code = "pending"
caudra.api.register_tool({{
    name = "start_plugin_job",
    description = "starts a plugin-owned job",
    schema = {MINIMAL_SCHEMA},
    audiences = {{ "main" }},
    handler = function()
        local id = caudra.fn.jobstart("sleep 0.1; printf plugin-output; exit 7", {{
            owner = "plugin",
            on_stdout = function(_, line) output = line end,
            on_exit = function(_, code) exit_code = tostring(code) end,
        }})
        return caudra.fn.jobwait(id, 1) == nil and "started" or "did not time out"
    end,
}})
caudra.api.register_tool({{
    name = "plugin_job_state",
    description = "reports plugin-owned job callbacks",
    schema = {MINIMAL_SCHEMA},
    audiences = {{ "main" }},
    handler = function()
        return output .. "/" .. exit_code
    end,
}})
"#
    );
    host.load_source("plugin_job", &src).unwrap();
    assert_eq!(
        exec_tool(&reg, "start_plugin_job", json!({})).unwrap(),
        "started"
    );

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let state = exec_tool(&reg, "plugin_job_state", json!({})).unwrap();
        if state == "plugin-output/7" {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "plugin-owned callbacks did not run: {state}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(unix)]
#[test]
fn unloading_plugin_kills_its_jobs() {
    let host = PluginHost::new(fresh_registry()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let pid_path = dir.path().join("job.pid");
    let src = format!(
        r#"caudra.fn.jobstart("printf %s $$ > '{}'; exec sleep 30", {{
            owner = "plugin",
        }})"#,
        pid_path.display()
    );
    host.load_source("plugin_job", &src).unwrap();

    // The shell creates the redirect target before printf writes to it,
    // so poll until the file holds a parseable pid, not until it exists.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let pid = loop {
        if let Ok(pid) = std::fs::read_to_string(&pid_path)
            .unwrap_or_default()
            .parse::<i32>()
        {
            break pid;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "plugin job did not publish its process id"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    let pid = Pid::from_raw(pid).unwrap();
    assert!(test_kill_process_group(pid).is_ok());

    host.unload("plugin_job").unwrap();

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while test_kill_process_group(pid).is_ok() {
        assert!(
            std::time::Instant::now() < deadline,
            "plugin process group survived unload"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn vm_recovers_after_async_job_tool() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"
caudra.api.register_tool({{
    name = "async_first",
    description = "async tool",
    schema = {MINIMAL_SCHEMA},
    audiences = {{ "main" }},
    handler = function(input, ctx)
        caudra.fn.jobstart("echo hi", {{
            on_exit = function(job_id, code) ctx:finish("ok1") end
        }})
    end
}})
caudra.api.register_tool({{
    name = "sync_after",
    description = "sync tool",
    schema = {MINIMAL_SCHEMA},
    audiences = {{ "main" }},
    handler = function() return "ok2" end
}})
"#,
    );
    host.load_source("recovery", &src).unwrap();
    let out1 = exec_tool(&reg, "async_first", serde_json::json!({})).unwrap();
    assert_eq!(out1, "ok1");
    let out2 = exec_tool(&reg, "sync_after", serde_json::json!({})).unwrap();
    assert_eq!(out2, "ok2");
}

#[test]
fn setup_happy_path() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let raw = host
        .send_run_init_lua(
            "caudra.setup({ agent = { max_output_lines = 3000 } })".to_owned(),
            "test_init.lua".to_owned(),
            None,
        )
        .unwrap();
    let raw = raw.expect("expected Some(RawConfig)");
    assert_eq!(raw.agent.max_output_lines, Some(3000));
}

#[test_case::test_case(
    r#"caudra.setup({ agent = { compaction_buffer = 10000 } })"#,
    caudra_config::CompactionBuffer::Tokens(10_000)
    ; "compaction_buffer_tokens"
)]
#[test_case::test_case(
    r#"caudra.setup({ agent = { compaction_buffer = "15%" } })"#,
    caudra_config::CompactionBuffer::Percent(15)
    ; "compaction_buffer_percent"
)]
fn setup_compaction_buffer(lua_src: &str, expected: caudra_config::CompactionBuffer) {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let raw = host
        .send_run_init_lua(lua_src.to_owned(), "test_init.lua".to_owned(), None)
        .unwrap()
        .expect("expected Some(RawConfig)");
    assert_eq!(raw.agent.compaction_buffer, Some(expected));
}

#[test_case::test_case(
    "caudra.setup({ ui = { splash_animaton = false } })",
    UNKNOWN_FIELD_ERR
    ; "unknown_field"
)]
#[test_case::test_case(
    r#"caudra.setup({ agent = { max_output_lines = "not a number" } })"#,
    ""
    ; "wrong_type"
)]
#[test_case::test_case(
    "caudra.setup({ agent = { bash_timeout_secs = 120 } })",
    UNKNOWN_FIELD_ERR
    ; "moved_plugin_option"
)]
#[test_case::test_case(
    r#"caudra.setup({ provider = { allowed_models = "anthropic/*" } })"#,
    ""
    ; "model_policy_wrong_type"
)]
fn setup_rejects_bad_input(lua_src: &str, expected_substr: &str) {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let err = host
        .send_run_init_lua(lua_src.to_owned(), "test_init.lua".to_owned(), None)
        .expect_err("expected error");
    assert!(matches!(err, PluginError::Lua { .. }), "got: {err}");
    if !expected_substr.is_empty() {
        assert!(err.to_string().contains(expected_substr), "got: {err}");
    }
}

#[test]
fn setup_model_policy_lists() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let raw = host
        .send_run_init_lua(
            r#"caudra.setup({ provider = {
                allowed_models = { "anthropic/*", "openai/gpt-5" },
                excluded_models = { "*/*-preview" },
            } })"#
                .to_owned(),
            "test_init.lua".to_owned(),
            None,
        )
        .unwrap()
        .expect("expected Some(RawConfig)");
    assert_eq!(
        raw.provider.allowed_models,
        Some(vec!["anthropic/*".into(), "openai/gpt-5".into()])
    );
    assert_eq!(
        raw.provider.excluded_models,
        Some(vec!["*/*-preview".into()])
    );
}

#[test]
fn setup_double_call_error() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let err = host
        .send_run_init_lua(
            "caudra.setup({})\ncaudra.setup({})".to_owned(),
            "test_init.lua".to_owned(),
            None,
        )
        .expect_err("expected error for double setup");
    assert!(err.to_string().contains(ALREADY_CALLED_ERR), "got: {err}");
}

#[test]
fn setup_not_called_returns_none() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let raw = host
        .send_run_init_lua(
            "-- no setup call".to_owned(),
            "test_init.lua".to_owned(),
            None,
        )
        .unwrap();
    assert!(raw.is_none());
}

#[test]
fn setup_all_sections_at_once() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let raw = host
        .send_run_init_lua(
            r#"caudra.setup({
                always_yolo = true,
                always_fast = true,
                always_thinking = "adaptive",
                ui = { splash_animation = false, mouse_scroll_lines = 5, touch = "on" },
                agent = {
                    max_output_lines = 9000,
                    compaction_instructions = "Note plan.md",
                    post_compaction_instructions = "Re-read plan.md",
                },
                provider = { default_model = "anthropic/claude-opus-4-6" },
                storage = { max_log_files = 3 },
                plugins = { bash = { enabled = true, timeout_secs = 180 }, websearch = { enabled = false } },
            })"#
            .to_owned(),
            "test_init.lua".to_owned(),
            None,
        )
        .unwrap()
        .expect("expected Some(RawConfig)");
    assert_eq!(raw.always_yolo, Some(true));
    assert_eq!(raw.always_fast, Some(true));
    assert_eq!(
        raw.always_thinking,
        Some(AlwaysThinking::Mode("adaptive".into()))
    );
    assert_eq!(raw.ui.splash_animation, Some(false));
    assert_eq!(raw.ui.mouse_scroll_lines, Some(5));
    assert_eq!(raw.ui.touch, Some(TouchMode::On));
    assert_eq!(raw.agent.max_output_lines, Some(9000));
    assert_eq!(
        raw.agent.compaction_instructions.as_deref(),
        Some("Note plan.md")
    );
    assert_eq!(
        raw.agent.post_compaction_instructions.as_deref(),
        Some("Re-read plan.md")
    );
    assert_eq!(
        raw.provider.default_model.as_deref(),
        Some("anthropic/claude-opus-4-6")
    );
    assert_eq!(raw.storage.max_log_files, Some(3));
    assert_eq!(raw.plugins["bash"].enabled, Some(true));
    assert_eq!(
        raw.plugins["bash"].opts["timeout_secs"],
        serde_json::json!(180)
    );
    assert_eq!(raw.plugins["websearch"].enabled, Some(false));
}

const OPTS_PROBE_PLUGIN: &str = r#"
local opts = caudra.api.register_options({
    timeout_secs = { default = 120, min = 5, desc = "Timeout." },
    label = { type = "string", desc = "Label." },
})
caudra.api.register_tool({
    name = "opts_probe",
    description = "returns merged opts",
    schema = { type = "object", properties = {}, additionalProperties = false },
    audiences = { "main" },
    handler = function(input, ctx)
        return (caudra.json.encode({
            timeout_secs = opts.timeout_secs,
            label = opts.label,
        }))
    end
})
"#;

const UNKNOWN_OPTION_ERR: &str =
    "unknown option \"typo\" for plugins.opts_plugin (valid options: label, timeout_secs)";
const OPTION_TYPE_ERR: &str =
    "invalid value for plugins.opts_plugin.timeout_secs: expected integer";
const OPTION_MIN_ERR: &str =
    "invalid value for plugins.opts_plugin.timeout_secs: 1 is below minimum (5)";
const OPTION_DESC_ERR: &str = "option \"timeout_secs\": desc is required";
const OPTION_NO_TYPE_ERR: &str = "option \"bare\": type is required when there is no default";
const OPTION_SPEC_KEY_ERR: &str = "option \"timeout_secs\": unknown spec key \"mins\"";
const OPTION_DEFAULT_TYPE_ERR: &str =
    "option \"timeout_secs\": default 120 does not match type string";
const OPTION_DEFAULT_MIN_ERR: &str = "option \"timeout_secs\": default 1 is below min (5)";
const OPTION_MIN_ON_STRING_ERR: &str = "option \"label\": min is not allowed for type string";
const OPTION_RESERVED_ERR: &str = "option \"enabled\": reserved name";
const OPTION_TWICE_ERR: &str = "register_options: called more than once";
const UNDECLARED_OPTS_ERR: &str = "unknown options in plugins.bare_plugin: timeout_secs \
(this plugin declares no options via caudra.api.register_options)";

fn probe_opts(reg: &ToolRegistry) -> serde_json::Value {
    let out = exec_tool(reg, "opts_probe", serde_json::json!({})).unwrap();
    serde_json::from_str(&out).unwrap()
}

fn json_obj(v: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
    v.as_object().expect("test opts must be an object").clone()
}

#[test_case::test_case(
    serde_json::json!({}),
    serde_json::json!(120), serde_json::Value::Null
    ; "defaults_without_user_opts"
)]
#[test_case::test_case(
    serde_json::json!({ "timeout_secs": 30, "label": "x" }),
    serde_json::json!(30), serde_json::json!("x")
    ; "user_opts_win"
)]
fn register_options_merges(
    opts: serde_json::Value,
    timeout_secs: serde_json::Value,
    label: serde_json::Value,
) {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    host.load_source_with_opts("opts_plugin", OPTS_PROBE_PLUGIN, json_obj(opts))
        .unwrap();

    let snap = probe_opts(&reg);
    assert_eq!(snap["timeout_secs"], timeout_secs);
    assert_eq!(snap["label"], label);
}

#[test_case::test_case(serde_json::json!({ "typo": 1 }), UNKNOWN_OPTION_ERR ; "unknown_key")]
#[test_case::test_case(serde_json::json!({ "timeout_secs": "abc" }), OPTION_TYPE_ERR ; "wrong_type")]
#[test_case::test_case(serde_json::json!({ "timeout_secs": 12.5 }), OPTION_TYPE_ERR ; "float_for_integer")]
#[test_case::test_case(serde_json::json!({ "timeout_secs": 1 }), OPTION_MIN_ERR ; "below_min")]
fn register_options_rejects_bad_user_opts(opts: serde_json::Value, expected: &str) {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let err = host
        .load_source_with_opts("opts_plugin", OPTS_PROBE_PLUGIN, json_obj(opts))
        .expect_err("plugin load should fail");
    assert!(err.to_string().contains(expected), "got: {err}");
}

#[test_case::test_case(
    r#"caudra.api.register_options({ timeout_secs = { default = 120 } })"#,
    OPTION_DESC_ERR
    ; "missing_desc"
)]
#[test_case::test_case(
    r#"caudra.api.register_options({ bare = { desc = "no type or default" } })"#,
    OPTION_NO_TYPE_ERR
    ; "missing_type_and_default"
)]
#[test_case::test_case(
    r#"caudra.api.register_options({ timeout_secs = { default = 120, mins = 5, desc = "T." } })"#,
    OPTION_SPEC_KEY_ERR
    ; "unknown_spec_key"
)]
#[test_case::test_case(
    r#"caudra.api.register_options({ timeout_secs = { type = "string", default = 120, desc = "T." } })"#,
    OPTION_DEFAULT_TYPE_ERR
    ; "default_contradicts_type"
)]
#[test_case::test_case(
    r#"caudra.api.register_options({ timeout_secs = { default = 1, min = 5, desc = "T." } })"#,
    OPTION_DEFAULT_MIN_ERR
    ; "default_below_min"
)]
#[test_case::test_case(
    r#"caudra.api.register_options({ label = { type = "string", min = 1, desc = "L." } })"#,
    OPTION_MIN_ON_STRING_ERR
    ; "min_on_string"
)]
#[test_case::test_case(
    r#"caudra.api.register_options({ enabled = { default = true, desc = "E." } })"#,
    OPTION_RESERVED_ERR
    ; "reserved_enabled"
)]
#[test_case::test_case(
    r#"
    caudra.api.register_options({ a = { default = 1, desc = "A." } })
    caudra.api.register_options({ b = { default = 2, desc = "B." } })
    "#,
    OPTION_TWICE_ERR
    ; "called_twice"
)]
fn register_options_rejects_bad_spec(src: &str, expected: &str) {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let err = host
        .load_source("opts_plugin", src)
        .expect_err("plugin load should fail");
    assert!(err.to_string().contains(expected), "got: {err}");
}

#[test]
fn undeclared_opts_fail_the_load() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let err = host
        .load_source_with_opts(
            "bare_plugin",
            "local x = 1",
            json_obj(serde_json::json!({ "timeout_secs": 30 })),
        )
        .expect_err("plugin load should fail");
    assert!(err.to_string().contains(UNDECLARED_OPTS_ERR), "got: {err}");
}

#[test_case::test_case("true", AlwaysThinking::Toggle(true) ; "bool")]
#[test_case::test_case("8192", AlwaysThinking::Budget(8192) ; "number")]
#[test_case::test_case("\"adaptive\"", AlwaysThinking::Mode("adaptive".into()) ; "string")]
fn setup_always_thinking_variants(lua_val: &str, expected: AlwaysThinking) {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let raw = host
        .send_run_init_lua(
            format!("caudra.setup({{ always_thinking = {lua_val} }})"),
            "test_init.lua".to_owned(),
            None,
        )
        .unwrap()
        .expect("expected Some(RawConfig)");
    assert_eq!(raw.always_thinking, Some(expected));
}

#[test]
fn setup_no_tool_registration_in_init_env() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let err = host
        .send_run_init_lua(
            r#"caudra.register_tool({
                name = "sneaky",
                description = "should fail",
                audiences = { "main" },
                handler = function() return "nope" end
            })"#
            .to_owned(),
            "test_init.lua".to_owned(),
            None,
        )
        .expect_err("register_tool should not be available in init.lua env");
    assert!(
        matches!(err, PluginError::Lua { .. }),
        "expected Lua error, got: {err}"
    );
}

#[test]
fn register_command_happy_path() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    host.load_source(
        "cmd_plugin",
        r#"
        caudra.api.register_command({
            name = "/hello",
            description = "says hello",
            handler = function(opts) end,
        })
        "#,
    )
    .unwrap();

    let reader = host.command_reader();
    let snap = reader.load();
    assert_eq!(snap.commands.len(), 1);
    assert_eq!(snap.commands[0].name.as_ref(), "/hello");
    assert_eq!(snap.commands[0].description.as_ref(), "says hello");
    assert_eq!(snap.commands[0].plugin.as_ref(), "cmd_plugin");
}

#[test_case::test_case("" => 0 ; "default_zero")]
#[test_case::test_case("nargs = 0," => 0 ; "zero")]
#[test_case::test_case("nargs = 1," => 1 ; "one")]
#[test_case::test_case(r#"nargs = "?","# => 1 ; "zero_or_one")]
#[test_case::test_case(r#"nargs = "*","# => usize::MAX ; "any")]
#[test_case::test_case(r#"nargs = "+","# => usize::MAX ; "one_or_more")]
fn register_command_nargs_values(nargs_field: &str) -> usize {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    host.load_source(
        "cmd_nargs",
        &format!(
            r#"caudra.api.register_command({{ name = "/test", {nargs_field} handler = function() end }})"#
        ),
    )
    .unwrap();

    host.command_reader().load().commands[0].max_args
}

#[test_case::test_case("a  b c", "a  b c|a,b,c" ; "raw_text_and_split_list")]
#[test_case::test_case("", "|" ; "empty_args")]
fn command_handler_receives_args_and_fargs(args: &str, expected_flash: &str) {
    let host = PluginHost::new(fresh_registry()).unwrap();
    host.load_source(
        "p",
        r#"
        caudra.api.register_command({
            name = "/echo",
            nargs = "*",
            handler = function(opts)
                caudra.ui.flash(opts.args .. "|" .. table.concat(opts.fargs, ","))
            end,
        })
        "#,
    )
    .unwrap();
    let rx = host.ui_action_rx();
    host.event_handle()
        .run_command(Arc::from("p"), Arc::from("/echo"), args.into(), 0, None);

    let action = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("command handler did not run");
    assert!(matches!(action, caudra_lua::UiAction::Flash(msg) if msg == expected_flash));
}

const RUN_COMMAND_NO_ACTION: &str = "run_command did not reach the UI";

/// `/go` asks for `/cd ~/src` and flashes the `ok, err` pair it gets back. The
/// command line travels untouched, since the UI is the side that parses it, and
/// a handler reached at depth 0 asks for depth 1 so a chain of aliases keeps
/// counting toward the cap.
#[test_case::test_case(Ok(()), "true|nil" ; "dispatched")]
#[test_case::test_case(Err("unknown command".into()), "nil|unknown command" ; "rejected")]
fn run_command_round_trips_through_ui(reply: Result<(), String>, expected_flash: &str) {
    let host = PluginHost::new(fresh_registry()).unwrap();
    host.load_source(
        "p",
        r#"
        caudra.api.register_command({
            name = "/go",
            handler = function()
                local ok, err = caudra.api.run_command("/cd ~/src")
                caudra.ui.flash(tostring(ok) .. "|" .. tostring(err))
            end,
        })
        "#,
    )
    .unwrap();
    let rx = host.ui_action_rx();
    host.event_handle()
        .run_command(Arc::from("p"), Arc::from("/go"), String::new(), 0, None);

    let caudra_lua::UiAction::RunCommand {
        cmdline,
        depth,
        reply_tx,
    } = rx
        .recv_timeout(Duration::from_secs(5))
        .expect(RUN_COMMAND_NO_ACTION)
    else {
        panic!("{RUN_COMMAND_NO_ACTION}");
    };
    assert_eq!((cmdline.as_str(), depth), ("/cd ~/src", 1));
    reply_tx.send(reply).unwrap();

    let action = rx
        .recv_timeout(Duration::from_secs(5))
        .expect(RUN_COMMAND_NO_ACTION);
    assert!(matches!(action, caudra_lua::UiAction::Flash(msg) if msg == expected_flash));
}
#[test_case::test_case(
    r#"caudra.api.register_command({ name = "", handler = function() end })"#,
    "non-empty" ; "empty_name"
)]
#[test_case::test_case(
    r#"caudra.api.register_command({ name = "/test", description = "no handler" })"#,
    "handler" ; "missing_handler"
)]
#[test_case::test_case(
    r#"caudra.api.register_command({ name = "/test", nargs = -1, handler = function() end })"#,
    NARGS_ERR ; "negative_nargs"
)]
#[test_case::test_case(
    r#"caudra.api.register_command({ name = "/test", nargs = 2, handler = function() end })"#,
    NARGS_ERR ; "nargs_two"
)]
#[test_case::test_case(
    r#"caudra.api.register_command({ name = "/test", nargs = "!", handler = function() end })"#,
    NARGS_ERR ; "unknown_string_nargs"
)]
fn register_command_validation_rejects(src: &str, expected_err: &str) {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let err = host
        .load_source("bad_cmd", src)
        .expect_err("expected validation error");
    assert!(matches!(err, PluginError::Lua { .. }));
    assert!(err.to_string().contains(expected_err), "got: {err}");
}

#[test]
fn reload_replaces_commands() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    host.load_source(
        "reload_cmd",
        r#"caudra.api.register_command({ name = "/v1", handler = function() end })"#,
    )
    .unwrap();

    host.load_source(
        "reload_cmd",
        r#"caudra.api.register_command({ name = "/v2", handler = function() end })"#,
    )
    .unwrap();
    let snap = host.command_reader().load();
    assert_eq!(snap.commands.len(), 1);
    assert_eq!(snap.commands[0].name.as_ref(), "/v2");
}

#[test]
fn unload_clears_commands() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    host.load_source(
        "cmd_only",
        r#"caudra.api.register_command({ name = "/bye", handler = function() end })"#,
    )
    .unwrap();
    assert_eq!(host.command_reader().load().commands.len(), 1);

    host.unload("cmd_only").unwrap();
    assert_eq!(host.command_reader().load().commands.len(), 0);
}

#[test]
fn job_callback_finishes_after_handler_returns_nil() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "job_after_return",
            description = "on_exit finishes after handler returns nil",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function(input, ctx)
                caudra.fn.jobstart("true", {{
                    on_exit = function(_, code)
                        ctx:finish("exit=" .. tostring(code))
                    end,
                }})
                return nil
            end
        }})"#,
    );
    host.load_source("job_after_return", &src).unwrap();
    let out = exec_tool(&reg, "job_after_return", serde_json::json!({})).unwrap();
    assert_eq!(out, "exit=0");
}

#[test]
fn ctx_set_deadline_times_out() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "deadline_test",
            description = "uses ctx:set_deadline",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function(input, ctx)
                ctx:set_deadline(2)
                caudra.fn.jobstart("sleep 30", {{
                    on_exit = function(_, _) ctx:finish("should-not-reach") end,
                }})
                return nil
            end
        }})"#,
    );
    host.load_source("deadline_test", &src).unwrap();
    let err = exec_tool(&reg, "deadline_test", serde_json::json!({})).unwrap_err();
    assert!(err.contains(TIMED_OUT_SUBSTR), "got: {err}");
}

#[test]
fn ctx_set_deadline_twice_errors() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "deadline_twice",
            description = "calls set_deadline twice",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function(input, ctx)
                ctx:set_deadline(5)
                ctx:set_deadline(5)
            end
        }})"#,
    );
    host.load_source("deadline_twice", &src).unwrap();
    let err = exec_tool(&reg, "deadline_twice", serde_json::json!({})).unwrap_err();
    assert!(err.contains(DEADLINE_ALREADY_SET_ERR), "got: {err}");
}

const PARKED_DEADLINE_REPLY: &str = "partial: timeout";
const PARKED_DEADLINE_PLUGIN: &str = r#"
caudra.api.register_tool({
    name = "parked_deadline",
    description = "parks past its deadline, finishing from its cancel hook",
    schema = { type = "object", properties = {}, additionalProperties = false },
    audiences = { "main" },
    handler = function(input, ctx)
        ctx:set_deadline(1)
        caudra.async.on_cancel(function(reason)
            ctx:finish({ llm_output = "partial: " .. reason, is_error = true })
        end)
        caudra.fn.jobwait(caudra.fn.jobstart("sleep 30"))
        return "unreachable"
    end,
})
"#;

/// A handler parked in an await runs no Lua when its deadline lapses, so the
/// host is what ends it, by raising inside the await. Its cancel hooks still
/// get that last slice, and the reply they finish with beats the generic
/// timeout error, though the failure stays the timeout's. The handler that
/// already returned nil takes a different road out, unit tested in
/// `runtime.rs`.
#[test]
fn parked_handler_reports_its_hook_finish_reply_on_deadline() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    host.load_source("parked_deadline_plugin", PARKED_DEADLINE_PLUGIN)
        .unwrap();
    let ctx = stub_ctx(&AgentMode::Build);

    let result = exec_result_with_ctx(&reg, "parked_deadline", json!({}), &ctx);

    assert_eq!(result.output.unwrap_err(), PARKED_DEADLINE_REPLY);
    assert_eq!(result.failure, Some(ToolFailure::Timeout));
    drop(host);
}

#[test]
fn restore_rejects_a_replaced_plugin_contract() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let source = |body: &str| {
        format!(
            r#"caudra.api.register_tool({{
                name = "contract_restore",
                description = "t",
                schema = {MINIMAL_SCHEMA},
                audiences = {{ "main" }},
                handler = function() return "ok" end,
                restore = function()
                    local buf = caudra.ui.buf()
                    buf:line("{body}")
                    return buf
                end,
            }})"#
        )
    };
    host.load_source("contract_plugin", &source("old")).unwrap();
    let provenance = match &reg.get("contract_restore").unwrap().source {
        caudra_agent::tools::ToolSource::Lua {
            plugin, contract, ..
        } => caudra_agent::LuaToolProvenance {
            plugin: plugin.to_string(),
            contract: contract.to_string(),
            error_restore_allowed: true,
        },
        source => panic!("unexpected source: {source:?}"),
    };
    host.load_source("contract_plugin", &source("new")).unwrap();

    let handle = host.event_handle();
    let (tx, rx) = flume::unbounded();
    handle.request_restore(
        caudra_lua::RestoreItem {
            tool: Arc::from("contract_restore"),
            tool_use_id: "restore_id".into(),
            output: "ok".into(),
            input: serde_json::json!({}),
            is_error: false,
            tool_output_lines: ToolOutputLines::default(),
            theme_gen: None,
            clicks: Vec::new(),
            state: None,
            lua_provenance: Some(provenance),
        },
        caudra_agent::EventSender::new(tx, 0),
    );
    handle.wait_restore_complete_for_test();

    assert!(rx.is_empty());
}

#[test]
fn restore_rejects_an_error_that_never_reached_the_tool() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let source = format!(
        r#"caudra.api.register_tool({{
            name = "blocked_restore",
            description = "t",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function() return "ok" end,
            restore = function()
                local buf = caudra.ui.buf()
                buf:line("must not run")
                return buf
            end,
        }})"#
    );
    host.load_source("blocked_plugin", &source).unwrap();
    let provenance = match &reg.get("blocked_restore").unwrap().source {
        caudra_agent::tools::ToolSource::Lua {
            plugin, contract, ..
        } => caudra_agent::LuaToolProvenance {
            plugin: plugin.to_string(),
            contract: contract.to_string(),
            error_restore_allowed: false,
        },
        source => panic!("unexpected source: {source:?}"),
    };
    let handle = host.event_handle();
    let (tx, rx) = flume::unbounded();

    handle.request_restore(
        caudra_lua::RestoreItem {
            tool: Arc::from("blocked_restore"),
            tool_use_id: "restore_id".into(),
            output: "permission denied".into(),
            input: serde_json::json!({}),
            is_error: true,
            tool_output_lines: ToolOutputLines::default(),
            theme_gen: None,
            clicks: Vec::new(),
            state: None,
            lua_provenance: Some(provenance),
        },
        caudra_agent::EventSender::new(tx, 0),
    );
    handle.wait_restore_complete_for_test();

    assert!(rx.is_empty());
}

const RESTORE_PROBE_TOOL: &str = "restore_probe";
const RESTORE_PROBE_HEADER: &str = "echo marker";
const RESTORE_PROBE_PLUGIN: &str = r#"caudra.api.register_tool({
    name = "restore_probe",
    description = "t",
    schema = { type = "object", properties = {} },
    handler = function() return "ok" end,
    header = function()
        local buf = caudra.ui.buf()
        buf:set_lines(caudra.ui.highlight("echo marker", "bash"))
        return buf
    end,
    restore = function(_, output)
        local buf = caudra.ui.buf()
        buf:line("restored " .. output)
        return buf
    end,
})"#;

fn restore_item(tool: &str, tool_use_id: &str) -> caudra_lua::RestoreItem {
    caudra_lua::RestoreItem {
        tool: Arc::from(tool),
        tool_use_id: tool_use_id.to_owned(),
        output: "ok".to_owned(),
        input: json!({}),
        is_error: false,
        tool_output_lines: ToolOutputLines::default(),
        theme_gen: None,
        clicks: Vec::new(),
        state: None,
        lua_provenance: None,
    }
}

/// Restores every item, then waits for the tasks they spawned, so async
/// header work has landed before the events are read.
fn restore_events(items: Vec<caudra_lua::RestoreItem>) -> Vec<caudra_agent::AgentEvent> {
    let host = PluginHost::new(fresh_registry()).unwrap();
    host.load_source("restore_probe_plugin", RESTORE_PROBE_PLUGIN)
        .unwrap();
    let handle = host.event_handle();
    let (tx, rx) = flume::unbounded();
    let event_tx = caudra_agent::EventSender::new(tx, 0);
    for item in items {
        handle.request_restore(item, event_tx.clone());
    }
    handle.wait_restore_complete_for_test();
    host.load_source("barrier", "").unwrap();
    rx.drain().map(|envelope| envelope.event).collect()
}

#[test]
fn restore_skips_unknown_tools_and_delivers_each_known_one() {
    let events = restore_events(vec![
        restore_item("definitely_not_a_tool", "unknown"),
        restore_item(RESTORE_PROBE_TOOL, "a"),
        restore_item(RESTORE_PROBE_TOOL, "b"),
    ]);

    let mut restored: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            caudra_agent::AgentEvent::ToolSnapshot { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    restored.sort_unstable();
    restored.dedup();
    assert_eq!(restored, ["a", "b"]);
}

#[test]
fn restore_header_may_await_async_apis() {
    let events = restore_events(vec![restore_item(RESTORE_PROBE_TOOL, "header")]);

    let header = events
        .iter()
        .rev()
        .find_map(|event| match event {
            caudra_agent::AgentEvent::ToolHeaderSnapshot { snapshot, .. } => Some(snapshot.text()),
            _ => None,
        })
        .expect("restore must publish a header");
    assert!(header.contains(RESTORE_PROBE_HEADER), "header: {header}");
}

/// A plugin presenting another tool's call reads the registry: native tools
/// have no Lua header, so `tool_header` must ask the tool itself.
#[test]
fn tool_registry_apis_see_native_tools() {
    let reg = fresh_registry();
    reg.register(
        Arc::new(UsageTool),
        ToolSource::Native {
            owner: "test".into(),
            contract: "test".into(),
            trusted: true,
        },
    )
    .unwrap();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    host.load_source(
        "registry_reader",
        &format!(
            r#"
            assert(caudra.api.tool_header("{USAGE_TOOL_NAME}", {{}}) == "{USAGE_TOOL_NAME}")
            assert(caudra.api.tool_header("no_such_tool", {{}}) == "no_such_tool")
            local seen
            for _, tool in ipairs(caudra.api.get_tools({{ config = {{ disabled_tools = {{ "{USAGE_TOOL_NAME}" }} }} }})) do
                if tool.name == "{USAGE_TOOL_NAME}" then seen = tool end
            end
            assert(seen, "get_tools must list native tools")
            assert(seen.enabled == false, "disabled_tools must clear enabled")
            "#
        ),
    )
    .unwrap();
}

fn exec_tool_with_perms(
    perms: caudra_lua::PluginPermissions,
    src: &str,
    tool: &str,
    input: serde_json::Value,
) -> Result<String, String> {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    host.load_source_with_permissions("perm_test", src, perms)
        .unwrap();
    exec_tool(&reg, tool, input)
}

fn perm_tool_src(name: &str, handler_body: &str) -> String {
    format!(
        r#"caudra.api.register_tool({{
            name = "{name}",
            description = "d",
            schema = {{ type = "object", properties = {{}}, additionalProperties = false }},
            handler = function(input, ctx)
                {handler_body}
            end,
        }})"#
    )
}

#[test_case::test_case(
    "read_deny",
    r#"local ok, err = pcall(function() caudra.fs.read("/etc/hostname") end)
                return tostring(err)"#,
    "fs_read"
    ; "fs_read_denied"
)]
#[test_case::test_case(
    "write_deny",
    r#"local ok, err = pcall(function() caudra.fs.write("/tmp/test", "x") end)
                return tostring(err)"#,
    "fs_write"
    ; "fs_write_denied"
)]
#[test_case::test_case(
    "run_deny",
    r#"local ok, err = pcall(function() caudra.fn.jobstart("echo hi") end)
                return tostring(err)"#,
    "run"
    ; "run_denied"
)]
fn denied_permission_blocks_api(tool_name: &str, handler_body: &str, expected_perm: &str) {
    let src = perm_tool_src(tool_name, handler_body);
    let result = exec_tool_with_perms(
        caudra_lua::PluginPermissions::denied(),
        &src,
        tool_name,
        serde_json::json!({}),
    )
    .unwrap();
    assert!(result.contains(PERMISSION_DENIED_MSG), "got: {result}");
    assert!(result.contains(expected_perm), "got: {result}");
}

#[test]
fn user_plugin_with_fs_read_can_read_but_not_write() {
    let src = perm_tool_src(
        "rw_test",
        r#"local read_ok = pcall(function() caudra.fs.read("/dev/null") end)
                local write_ok = pcall(function() caudra.fs.write("/tmp/test", "x") end)
                return "read=" .. tostring(read_ok) .. ",write=" .. tostring(write_ok)"#,
    );
    let mut perms = caudra_lua::PluginPermissions::denied();
    perms.set(caudra_lua::Permission::FsRead, true);
    let result = exec_tool_with_perms(perms, &src, "rw_test", serde_json::json!({})).unwrap();
    assert!(result.contains("read=true"), "got: {result}");
    assert!(result.contains("write=false"), "got: {result}");
}

#[test]
fn builtin_plugin_has_all_permissions() {
    let src = perm_tool_src(
        "trusted_test",
        r#"local cwd_ok = pcall(function() caudra.uv.cwd() end)
                local env_ok = pcall(function() caudra.env.state_dir() end)
                return "cwd=" .. tostring(cwd_ok) .. ",env=" .. tostring(env_ok)"#,
    );
    let result = exec_tool_with_perms(
        caudra_lua::PluginPermissions::trusted(),
        &src,
        "trusted_test",
        serde_json::json!({}),
    )
    .unwrap();
    assert!(result.contains("cwd=true"), "got: {result}");
    assert!(result.contains("env=true"), "got: {result}");
}

#[test]
fn env_permission_guards_uv_and_env() {
    let src = perm_tool_src(
        "env_guard_test",
        r#"local cwd_ok = pcall(function() caudra.uv.cwd() end)
                local home_ok = pcall(function() caudra.uv.os_homedir() end)
                local env_ok = pcall(function() caudra.env.state_dir() end)
                local exec_ok = pcall(function() caudra.fn.executable("ls") end)
                return "cwd=" .. tostring(cwd_ok) .. ",home=" .. tostring(home_ok) .. ",env=" .. tostring(env_ok) .. ",exec=" .. tostring(exec_ok)"#,
    );
    let result = exec_tool_with_perms(
        caudra_lua::PluginPermissions::denied(),
        &src,
        "env_guard_test",
        serde_json::json!({}),
    )
    .unwrap();
    assert!(result.contains("cwd=false"), "got: {result}");
    assert!(result.contains("home=false"), "got: {result}");
    assert!(result.contains("env=false"), "got: {result}");
    assert!(result.contains("exec=false"), "got: {result}");
}

const PATH_FIELD_SCHEMA: &str = r#"{
    type = "object",
    properties = { path = { type = "string" } },
    required = { "path" },
}"#;

#[test_case::test_case(STRING_FIELD_SCHEMA, "nonexistent" ; "missing_field")]
#[test_case::test_case(NON_STRING_FIELD_SCHEMA, "count" ; "non_string_field")]
fn mutable_path_invalid_rejected(schema: &str, scope_field: &str) {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();

    let src = format!(
        r#"caudra.api.register_tool({{
            name = "bad_mpath",
            description = "test",
            schema = {schema},
            mutable_path = "{scope_field}",
            handler = function() return "" end
        }})"#,
    );
    let err = host
        .load_source("bad_mpath_plugin", &src)
        .expect_err("expected error for invalid mutable_path");

    assert!(matches!(err, PluginError::Lua { .. }));
    assert!(
        err.to_string().contains("mutable_path")
            && err.to_string().contains(INVALID_PERMISSION_SCOPE_ERR),
        "got: {err}"
    );
}

#[test]
fn mutable_path_returns_path_from_input() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();

    let src = format!(
        r#"caudra.api.register_tool({{
            name = "mp_read",
            description = "test",
            schema = {PATH_FIELD_SCHEMA},
            mutable_path = "path",
            handler = function() return "" end
        }})"#,
    );
    host.load_source("mp_read_plugin", &src).unwrap();

    let entry = reg.get("mp_read").expect("tool not registered");
    let inv = entry
        .tool
        .parse(&serde_json::json!({ "path": "/tmp/foo.txt" }))
        .expect("parse failed");
    assert_eq!(inv.mutable_path(), Some(Path::new("/tmp/foo.txt")));
}

#[test]
fn pure_functions_not_guarded() {
    let src = perm_tool_src(
        "pure_test",
        r#"local dirname_ok = pcall(function() caudra.fs.dirname("/foo/bar") end)
                local basename_ok = pcall(function() caudra.fs.basename("/foo/bar") end)
                local json_ok = pcall(function() caudra.json.encode({a=1}) end)
                return "dirname=" .. tostring(dirname_ok) .. ",basename=" .. tostring(basename_ok) .. ",json=" .. tostring(json_ok)"#,
    );
    let result = exec_tool_with_perms(
        caudra_lua::PluginPermissions::denied(),
        &src,
        "pure_test",
        serde_json::json!({}),
    )
    .unwrap();
    assert!(result.contains("dirname=true"), "got: {result}");
    assert!(result.contains("basename=true"), "got: {result}");
    assert!(result.contains("json=true"), "got: {result}");
}

#[test]
fn runaway_allocation_hits_memory_limit_instead_of_oom() {
    const LIMITED: &str = "limited";
    let src = r#"
        local ok, err = pcall(function()
            local t = {}
            local chunk = string.rep("x", 1024 * 1024)
            while true do
                t[#t + 1] = chunk .. tostring(#t)
            end
        end)
        if ok then error("expected allocation to fail under the memory limit") end
        if not string.find(tostring(err), "memory") then
            error("expected an out-of-memory error, got: " .. tostring(err))
        end
    "#;
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    host.load_source(LIMITED, src)
        .expect("plugin should hit the memory limit and recover, not crash the process");
}

#[test]
fn start_hook_publishes_live_buf_for_tool_use_id() {
    let (reg, _host) = start_hook_fixture();
    let rx = run_start(&reg, "st_tool", serde_json::json!({"code": "line1\nline2"}));
    let body = recv_live_buf(&rx, START_TOOL_USE_ID).expect("start must publish a LiveToolBuf");
    let text = body.take().text();
    assert!(text.contains("line1"), "preview must render input: {text}");
}

#[test]
fn start_hook_error_does_not_fail_tool() {
    let (reg, _host) = start_hook_fixture();
    let _rx = run_start(&reg, "st_boom", serde_json::json!({"code": "x"}));
    let out = exec_tool(&reg, "st_boom", serde_json::json!({"code": "x"})).expect("handler ok");
    assert_eq!(out, "handled");
}

#[test]
fn start_skipped_for_tool_without_start_fn() {
    let (reg, _host) = start_hook_fixture();
    let rx = run_start(&reg, "st_plain", serde_json::json!({"code": "x"}));
    assert!(
        recv_live_buf(&rx, START_TOOL_USE_ID).is_none(),
        "no start fn must mean no preview"
    );
}

/// `start` runs before permission checks, so its ctx can read and preview
/// but dispatch/finish/deadline must come back as `(nil, err)`.
#[test]
fn start_ctx_capabilities() {
    let (reg, _host) = start_hook_fixture();
    let rx = run_start(&reg, "st_probe", serde_json::json!({"code": "x"}));
    let body = recv_live_buf(&rx, START_TOOL_USE_ID).expect("probe publishes a buf");
    let text = body.take().text();
    assert_eq!(
        text, "call_tool_err finish_err deadline_err config_ok cancelled_ok audience_ok tol_ok",
        "start ctx capability matrix mismatch"
    );
}

const START_TOOL_USE_ID: &str = "start-tu-1";

fn start_hook_fixture() -> (Arc<ToolRegistry>, PluginHost) {
    let src = format!(
        r#"
local function preview(input, ctx)
    local buf = caudra.ui.buf()
    buf:set_lines({{ input.code }})
    ctx:live_buf(buf)
end
caudra.api.register_tool({{
    name = "st_tool",
    description = "test",
    schema = {CODE_SCHEMA},
    start = preview,
    handler = function(input, ctx) return "handled" end,
}})
caudra.api.register_tool({{
    name = "st_boom",
    description = "test",
    schema = {CODE_SCHEMA},
    start = function(input, ctx) error("boom") end,
    handler = function(input, ctx) return "handled" end,
}})
caudra.api.register_tool({{
    name = "st_plain",
    description = "test",
    schema = {CODE_SCHEMA},
    handler = function(input, ctx) return "handled" end,
}})
caudra.api.register_tool({{
    name = "st_probe",
    description = "test",
    schema = {CODE_SCHEMA},
    start = function(input, ctx)
        local parts = {{}}
        local function pair_err(v, e)
            return v == nil and type(e) == "string"
        end
        parts[1] = pair_err(caudra.agent.call_tool(ctx, "st_plain", {{ code = "x" }})) and "call_tool_err"
            or "call_tool_ok"
        parts[2] = pair_err(ctx:finish("x")) and "finish_err" or "finish_ok"
        parts[3] = pair_err(ctx:set_deadline(5)) and "deadline_err" or "deadline_ok"
        parts[4] = type(ctx:config()) == "table" and "config_ok" or "config_bad"
        parts[5] = ctx:cancelled() == false and "cancelled_ok" or "cancelled_bad"
        parts[6] = type(ctx:audience()) == "string" and "audience_ok" or "audience_bad"
        parts[7] = type(ctx:tool_output_lines()) == "table" and "tol_ok" or "tol_bad"
        local buf = caudra.ui.buf()
        buf:set_lines({{ table.concat(parts, " ") }})
        ctx:live_buf(buf)
    end,
    handler = function(input, ctx) return "handled" end,
}})
"#
    );
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    host.load_source("start_hooks", &src).unwrap();
    (reg, host)
}

/// `start` is awaited to completion, so the returned receiver already holds
/// everything the hook emitted.
fn run_start(
    reg: &ToolRegistry,
    name: &str,
    input: serde_json::Value,
) -> flume::Receiver<caudra_agent::Envelope> {
    let (tx, rx) = flume::unbounded::<caudra_agent::Envelope>();
    let event_tx = caudra_agent::EventSender::new(tx, 0);
    let ctx = caudra_agent::tools::test_support::stub_ctx_with(
        &caudra_agent::AgentMode::Build,
        Some(&event_tx),
        Some(START_TOOL_USE_ID),
    );
    let inv = reg
        .get(name)
        .unwrap_or_else(|| panic!("tool {name} not registered"))
        .tool
        .parse(&input)
        .expect("parse failed");
    smol::block_on(inv.start(&ctx));
    rx
}

fn recv_live_buf(
    rx: &flume::Receiver<caudra_agent::Envelope>,
    id: &str,
) -> Option<Arc<caudra_agent::SharedBuf>> {
    rx.drain().find_map(|env| match env.event {
        caudra_agent::AgentEvent::LiveToolBuf { id: got, body } if got == id => Some(body),
        _ => None,
    })
}

#[test]
fn start_annotation_timeout_happy_path() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "sa_to",
            description = "test",
            schema = {TIMEOUT_SCHEMA},
            start_annotation = {{ field = "timeout", kind = "timeout" }},
            handler = function(input, ctx) return "" end
        }})"#,
    );
    host.load_source("sa_to_plugin", &src).unwrap();
    let entry = reg.get("sa_to").expect("tool not registered");
    let inv = entry
        .tool
        .parse(&serde_json::json!({"timeout": 90}))
        .expect("parse failed");
    assert_eq!(
        inv.start_annotation(),
        Some(timeout_annotation(Duration::from_secs(90)))
    );
}

#[test]
fn start_annotation_count_happy_path() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "sa_ct",
            description = "test",
            schema = {ARRAY_SCHEMA},
            start_annotation = "edits",
            handler = function(input, ctx) return "" end
        }})"#,
    );
    host.load_source("sa_ct_plugin", &src).unwrap();
    let entry = reg.get("sa_ct").expect("tool not registered");
    let inv = entry
        .tool
        .parse(&serde_json::json!({"edits": [1, 2, 3]}))
        .expect("parse failed");
    assert_eq!(inv.start_annotation(), Some("3 edits".to_owned()));
}

#[test_case::test_case(START_ANNOTATION_COUNT_NON_ARRAY_SRC, STRING_NAME_SCHEMA, "not in schema properties or not type 'array'" ; "start_annotation_count_non_array")]
fn registration_with_schema_rejects(fields: &str, schema: &str, expected_err: &str) {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            {fields},
            schema = {schema},
            handler = function(input, ctx) return "" end
        }})"#,
    );
    let err = host
        .load_source("schema_val_test", &src)
        .expect_err("expected validation error");
    assert!(matches!(err, PluginError::Lua { .. }));
    assert!(err.to_string().contains(expected_err), "got: {err}");
}

const SESSION_CLOSED_ERR: &str = "session closed";

#[test]
fn call_tool_resolves_lua_tool_and_reports_unknown() {
    let reg = Arc::clone(ToolRegistry::global_arc());
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    host.load_source("echo_plugin", ECHO_PLUGIN).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "call_tool_probe",
            description = "test",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function(input, ctx)
                local out, err, call_id = caudra.agent.call_tool(ctx, "echo_", {{ msg = "hello" }})
                if err ~= nil then return "unexpected err: " .. err end
                if type(call_id) ~= "string" then return "missing call id" end
                local out2, err2, call_id2 = caudra.agent.call_tool(ctx, "no_such_tool_xyz", {{}})
                if out2 ~= nil then return "unexpected output: " .. out2 end
                if err2 == nil then return "expected err for unknown tool" end
                if type(call_id2) ~= "string" or call_id2 == call_id then return "bad error call id" end
                return out
            end
        }})"#
    );
    host.load_source("call_tool_plugin", &src).unwrap();
    let out = exec_tool_in(
        &reg,
        "call_tool_probe",
        serde_json::json!({}),
        Some(Arc::clone(&reg)),
    )
    .unwrap();
    assert_eq!(out, "hello");
    host.unload("call_tool_plugin").unwrap();
    host.unload("echo_plugin").unwrap();
}

#[test_case::test_case(false ; "success")]
#[test_case::test_case(true ; "error")]
fn lua_model_suffix_reaches_parent_model_but_not_flattened_output(is_error: bool) {
    const VISIBLE_OUTPUT: &str = "visible output";
    const MODEL_SUFFIX: &str = "model-only context";

    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "model_suffix_probe",
            description = "test",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function()
                return {{
                    llm_output = "{VISIBLE_OUTPUT}",
                    model_suffix = "{MODEL_SUFFIX}",
                    is_error = {is_error},
                }}
            end,
        }})"#
    );
    host.load_source("model_suffix_plugin", &src).unwrap();
    let mut ctx = caudra_agent::tools::test_support::stub_ctx(&caudra_agent::AgentMode::Build);
    ctx.registry = Arc::clone(&reg);

    let done = smol::block_on(caudra_agent::agent::tool_dispatch::run(
        &reg,
        None,
        "t1".into(),
        "model_suffix_probe",
        &serde_json::json!({}),
        &ctx,
        caudra_agent::agent::tool_dispatch::Emit::Silent,
    ));

    assert_eq!(done.is_error, is_error);
    assert_eq!(done.output.as_text(), VISIBLE_OUTPUT);
    assert_eq!(done.model_suffix(), Some(MODEL_SUFFIX));
    let flattened = done.text_result();
    if is_error {
        assert_eq!(flattened.unwrap_err(), VISIBLE_OUTPUT);
    } else {
        assert_eq!(flattened.unwrap(), VISIBLE_OUTPUT);
    }
    let message = caudra_agent::types::tool_results(vec![done]);
    assert!(matches!(
        &message.content[0],
        caudra_providers::ContentBlock::ToolResult { content, is_error: actual_error, .. }
            if content == "visible output\n\nmodel-only context" && *actual_error == is_error
    ));

    let caller = format!(
        r#"caudra.api.register_tool({{
            name = "model_suffix_caller",
            description = "test",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function(input, ctx)
                local output, err = caudra.agent.call_tool(ctx, "model_suffix_probe", {{}})
                return err or output
            end
        }})"#
    );
    host.load_source("model_suffix_caller_plugin", &caller)
        .unwrap();
    let called = exec_tool_in(
        &reg,
        "model_suffix_caller",
        json!({}),
        Some(Arc::clone(&reg)),
    )
    .unwrap();
    assert_eq!(called, format!("{VISIBLE_OUTPUT}\n\n{MODEL_SUFFIX}"));
}

#[test]
fn session_close_idempotent_and_prompt_after_close_errors() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "session_probe",
            description = "test",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function(input, ctx)
                local sess = caudra.agent.session(ctx, {{}})
                sess:close()
                sess:close()
                local result, err = sess:prompt("x")
                if result ~= nil then return "unexpected result" end
                return err or "no error"
            end
        }})"#
    );
    host.load_source("session_plugin", &src).unwrap();
    let out = exec_tool(&reg, "session_probe", serde_json::json!({})).unwrap();
    assert_eq!(out, SESSION_CLOSED_ERR);
}

#[test]
fn session_task_id_reopens_completed_history() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "session_continue_probe",
            description = "test",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function(input, ctx)
                local first, first_err = caudra.agent.session(ctx, {{}})
                if first_err then return first_err end
                local task_id = first:id()
                first:close()
                local continued, continued_err = caudra.agent.session(ctx, {{ task_id = task_id }})
                if continued_err then return continued_err end
                local continued_id = continued:id()
                continued:close()
                return continued_id
            end
        }})"#
    );
    host.load_source("session_continue_plugin", &src).unwrap();
    let out = exec_tool(&reg, "session_continue_probe", serde_json::json!({})).unwrap();
    assert!(out.starts_with("session-"), "got: {out}");
}

const MODE_MISMATCH_ERR: &str = "uses `build` mode, not requested `plan` mode";

/// An omitted mode is the caller's own, so a task opened from build mode can
/// build. The stored spec is what a continuation is then held to.
#[test]
fn task_session_inherits_the_caller_mode_and_locks_continuation_identity() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "task_session_spec_probe",
            description = "test",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function(input, ctx)
                local first, first_err = caudra.agent.session(ctx, {{ task = true }})
                if first_err then return first_err end
                local task_id = first:id()
                first:close()
                local continued, continued_err = caudra.agent.session(ctx, {{
                    task = true,
                    task_id = task_id,
                    mode = "plan",
                }})
                if continued then return "unexpected continuation" end
                return task_id .. "\n" .. continued_err
            end
        }})"#
    );
    host.load_source("task_session_spec_plugin", &src).unwrap();
    let entry = reg.get("task_session_spec_probe").unwrap();
    let invocation = entry.tool.parse(&json!({})).unwrap();
    let mut ctx = caudra_agent::tools::test_support::stub_ctx(&caudra_agent::AgentMode::Build);
    ctx.registry = Arc::clone(&reg);
    let history = ctx.subagent_history.clone();
    let result = smol::block_on(invocation.execute(&ctx)).output.unwrap();
    let output = result.as_display_text();
    let (task_id, error) = output.split_once('\n').unwrap();

    assert!(error.contains(MODE_MISMATCH_ERR), "got: {error}");
    let snapshot = history.snapshot();
    let spec = snapshot.records()[task_id].spec().unwrap();
    assert_eq!(spec.profile_name, "builtin");
    assert_eq!(spec.mode, caudra_agent::SubagentTaskMode::Build);
    assert!(!history.is_active(task_id));
}

#[test]
fn plan_parent_cannot_launch_build_task() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "task_build_escalation_probe",
            description = "test",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function(input, ctx)
                local session, err = caudra.agent.session(ctx, {{ task = true, mode = "build" }})
                if session then return "unexpected session" end
                return err
            end
        }})"#
    );
    host.load_source("task_build_escalation_plugin", &src)
        .unwrap();
    let entry = reg.get("task_build_escalation_probe").unwrap();
    let invocation = entry.tool.parse(&json!({})).unwrap();
    let ctx = caudra_agent::tools::test_support::stub_ctx(&caudra_agent::AgentMode::Plan(
        "/tmp/plan.md".into(),
    ));
    let output = smol::block_on(invocation.execute(&ctx))
        .output
        .unwrap()
        .as_display_text();

    assert_eq!(
        output,
        "build-mode task cannot be launched from a read-only or plan-mode parent"
    );
}

#[test]
fn plan_parent_cannot_launch_generic_build_session() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "generic_session_escalation_probe",
            description = "test",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function(input, ctx)
                local session, err = caudra.agent.session(ctx, {{}})
                if session then return "unexpected session" end
                return err
            end
        }})"#
    );
    host.load_source("generic_session_escalation_plugin", &src)
        .unwrap();
    let entry = reg.get("generic_session_escalation_probe").unwrap();
    let invocation = entry.tool.parse(&json!({})).unwrap();
    let ctx = caudra_agent::tools::test_support::stub_ctx(&caudra_agent::AgentMode::Plan(
        "/tmp/plan.md".into(),
    ));
    let output = smol::block_on(invocation.execute(&ctx))
        .output
        .unwrap()
        .as_display_text();

    assert_eq!(
        output,
        "generic subagent sessions cannot be launched from a read-only or plan-mode parent"
    );
}

#[test_case::test_case("{ audience = 'wurkflow' }", "unknown audience: wurkflow" ; "unknown_audience")]
#[test_case::test_case("{ task_id = 'missing' }", "unknown subagent task ID `missing`" ; "unknown_task_id")]
#[test_case::test_case("{ local_tools = { foo = { handler = function() return '' end } } }", "local_tools.foo: 'description' is required" ; "local_tool_missing_description")]
#[test_case::test_case("{ local_tools = { foo = { description = 'd' } } }", "local_tools.foo: 'handler' is required" ; "local_tool_missing_handler")]
#[test_case::test_case("{ audience = 'research_sub', local_tools = { foo = { description = 'd', input_schema = { type = 'object' }, effect = 'read_only', handler = function() return '' end } } }", "generic research sessions cannot install caller-defined local tools" ; "research_local_tool")]
#[test_case::test_case("{ task = true, mode = 'build', local_tools = { structured_output = { description = 'd', input_schema = { type = 'object' }, effect = 'read_only', handler = function() return '' end } } }", TASK_LOCAL_TOOLS_RESERVED ; "untrusted_build_output")]
#[test_case::test_case("{ task = true, mode = 'plan', local_tools = { structured_output = { description = 'd', input_schema = { type = 'object' }, effect = 'read_only', handler = function() return '' end } } }", TASK_LOCAL_TOOLS_RESERVED ; "untrusted_plan_output")]
fn session_opts_validation_rejects(opts: &str, expected: &str) {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "session_opts_probe",
            description = "test",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function(input, ctx)
                local sess, err = caudra.agent.session(ctx, {opts})
                if sess ~= nil then return "unexpected session" end
                return err or "no error"
            end
        }})"#
    );
    host.load_source("session_opts_plugin", &src).unwrap();
    let out = exec_tool(&reg, "session_opts_probe", serde_json::json!({})).unwrap();
    assert!(out.contains(expected), "got: {out}");
}

fn load_img_tool(host: &PluginHost) {
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "img_probe",
            description = "test",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function(input, ctx)
                return {{
                    llm_output = "[image: test 1x1]",
                    image = {{ media_type = "image/png", data = "aGVsbG8=" }},
                }}
            end
        }})"#
    );
    host.load_source("img_plugin", &src).unwrap();
}

#[test]
fn lua_tool_image_reply_maps_to_image_output() {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    load_img_tool(&host);
    let out = exec_tool_output(&reg, "img_probe", serde_json::json!({})).unwrap();
    let caudra_agent::ToolOutput::Image { source, text } = out else {
        panic!("expected Image output, got {out:?}");
    };
    assert_eq!(source.media_type, caudra_agent::ImageMediaType::Png);
    assert_eq!(source.data().map(|data| &**data), Some("aGVsbG8="));
    assert_eq!(text, "[image: test 1x1]");
}

#[test]
fn call_tool_flattens_image_output_with_not_visible_note() {
    use caudra_agent::IMAGE_NOT_VISIBLE_NOTE;

    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    load_img_tool(&host);
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "img_caller",
            description = "test",
            schema = {MINIMAL_SCHEMA},
            audiences = {{ "main" }},
            handler = function(input, ctx)
                local out, err = caudra.agent.call_tool(ctx, "img_probe", {{}})
                return err or out
            end
        }})"#
    );
    host.load_source("img_caller_plugin", &src).unwrap();
    let out = exec_tool_in(
        &reg,
        "img_caller",
        serde_json::json!({}),
        Some(Arc::clone(&reg)),
    )
    .unwrap();
    assert_eq!(out, format!("[image: test 1x1] ({IMAGE_NOT_VISIBLE_NOTE})"));
}

#[test]
fn view_image_tool_returns_image_output() {
    use base64::Engine as _;

    let (reg, _host) = view_image_host();

    let audience = reg.get("view_image").unwrap().tool.audience();
    assert!(audience.contains(caudra_agent::tools::ToolAudience::MAIN));

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tiny.png");
    let img = image::DynamicImage::new_rgb8(4, 2);
    img.save_with_format(&path, image::ImageFormat::Png)
        .unwrap();

    let out = exec_tool_output(
        &reg,
        "view_image",
        serde_json::json!({"path": path.to_str().unwrap()}),
    )
    .unwrap();
    let caudra_agent::ToolOutput::Image { source, text } = out else {
        panic!("expected Image output, got {out:?}");
    };
    assert_eq!(source.media_type, caudra_agent::ImageMediaType::Png);
    assert!(text.contains("tiny.png"), "caption: {text}");
    assert!(text.contains("4x2"), "caption: {text}");
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(&**source.data().unwrap())
        .unwrap();
    assert_eq!(decoded, std::fs::read(&path).unwrap());
}

#[test]
fn view_image_tool_rejects_non_image() {
    let (reg, _host) = view_image_host();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("notes.txt");
    std::fs::write(&path, "plain text").unwrap();
    let err = exec_tool_output(
        &reg,
        "view_image",
        serde_json::json!({"path": path.to_str().unwrap()}),
    )
    .unwrap_err();
    assert!(err.contains("not an image"), "got: {err}");
}

fn probe_output(data: &str) -> (image::ImageFormat, u32, u32) {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .unwrap();
    let reader = image::ImageReader::new(std::io::Cursor::new(&bytes))
        .with_guessed_format()
        .unwrap();
    let format = reader.format().unwrap();
    let (w, h) = reader.into_dimensions().unwrap();
    (format, w, h)
}

#[test]
fn view_image_downscales_oversized_png_with_honest_caption() {
    let (reg, _host) = view_image_host();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wide.png");
    image::DynamicImage::new_rgb8(2000, 100)
        .save_with_format(&path, image::ImageFormat::Png)
        .unwrap();

    let out = exec_tool_output(
        &reg,
        "view_image",
        serde_json::json!({"path": path.to_str().unwrap()}),
    )
    .unwrap();
    let caudra_agent::ToolOutput::Image { source, text } = out else {
        panic!("expected Image output, got {out:?}");
    };
    assert_eq!(source.media_type, caudra_agent::ImageMediaType::Png);
    assert!(text.contains("downscaled from 2000x100"), "caption: {text}");

    let (format, w, h) = probe_output(source.data().unwrap());
    assert_eq!(format, image::ImageFormat::Png);
    assert_eq!(w, 1568, "long edge must land exactly on the API limit");
    assert!(h <= 79, "aspect ratio broken: {w}x{h}");
    // Caption must report the dimensions actually shipped, not the original.
    assert!(text.contains(&format!("{w}x{h}")), "caption: {text}");
}

#[test]
fn view_image_oversized_gif_reencodes_to_png_first_frame() {
    let (reg, _host) = view_image_host();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("banner.gif");
    image::DynamicImage::new_rgb8(2000, 8)
        .save_with_format(&path, image::ImageFormat::Gif)
        .unwrap();

    let out = exec_tool_output(
        &reg,
        "view_image",
        serde_json::json!({"path": path.to_str().unwrap()}),
    )
    .unwrap();
    let caudra_agent::ToolOutput::Image { source, text } = out else {
        panic!("expected Image output, got {out:?}");
    };
    // gif encoding is unsupported, so downscaling forces png; the caption
    // must confess the downscale and the lost animation.
    assert_eq!(source.media_type, caudra_agent::ImageMediaType::Png);
    assert!(text.contains("downscaled from 2000x8"), "caption: {text}");
    assert!(text.contains("first frame only"), "caption: {text}");
    assert_eq!(
        probe_output(source.data().unwrap()).0,
        image::ImageFormat::Png
    );
}

#[test]
fn view_image_small_gif_passes_through_unchanged() {
    use base64::Engine as _;

    let (reg, _host) = view_image_host();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tiny.gif");
    image::DynamicImage::new_rgb8(4, 2)
        .save_with_format(&path, image::ImageFormat::Gif)
        .unwrap();

    let out = exec_tool_output(
        &reg,
        "view_image",
        serde_json::json!({"path": path.to_str().unwrap()}),
    )
    .unwrap();
    let caudra_agent::ToolOutput::Image { source, text } = out else {
        panic!("expected Image output, got {out:?}");
    };
    assert_eq!(source.media_type, caudra_agent::ImageMediaType::Gif);
    assert!(
        !text.contains("first frame only"),
        "pass-through keeps animation, caption must not claim otherwise: {text}"
    );
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(&**source.data().unwrap())
        .unwrap();
    assert_eq!(
        decoded,
        std::fs::read(&path).unwrap(),
        "under-limit gif must ship byte-identical, not re-encoded"
    );
}

/// The sessions picker parks its command handler in a `win:recv` loop while a
/// `caudra.async.run` task fetches the stored-session list. Queued async tasks
/// must run while the spawning handler is still parked, not wait for the next
/// unrelated lua-thread event.
#[test]
fn async_run_from_parked_command_handler_runs_promptly() {
    let host = PluginHost::new(fresh_registry()).unwrap();
    host.load_source(
        "p",
        r#"
        caudra.api.register_command({
            name = "/park",
            description = "parks forever",
            handler = function()
                caudra.async.run(function()
                    caudra.ui.flash("task-ran")
                end)
                caudra.async.await(1, function(_cb) end)
            end,
        })
        "#,
    )
    .unwrap();
    let rx = host.ui_action_rx();
    let handle = host.event_handle();
    handle.run_command(Arc::from("p"), Arc::from("/park"), String::new(), 0, None);

    let action = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("async.run task starved while its command handler was parked");
    assert!(matches!(action, caudra_lua::UiAction::Flash(msg) if msg == "task-ran"));
}

/// Job callbacks must fire while a detached command handler is parked
/// (the homepage `/standup` example: jobstart, then a `win:recv` loop).
#[test]
fn job_callbacks_fire_while_command_handler_parked() {
    let host = PluginHost::new(fresh_registry()).unwrap();
    host.load_source(
        "p",
        r#"
        caudra.api.register_command({
            name = "/stream",
            description = "streams job output while parked",
            handler = function()
                caudra.fn.jobstart("echo hi", {
                    on_stdout = function(_, line) caudra.ui.flash("job:" .. line) end,
                })
                caudra.async.await(1, function(_cb) end)
            end,
        })
        "#,
    )
    .unwrap();
    let rx = host.ui_action_rx();
    let handle = host.event_handle();
    handle.run_command(Arc::from("p"), Arc::from("/stream"), String::new(), 0, None);

    let action = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("job callbacks starved while command handler was parked");
    assert!(matches!(action, caudra_lua::UiAction::Flash(msg) if msg == "job:hi"));
}

const GUARD_PLUGIN: &str = "gate";
const ECHO_TOOL: &str = "echo_";
const ECHO_MSG: &str = "hello";
const GUARD_REASON: &str = "echo is off limits";
const GUARD_CWD: &str = "/tmp";
const GUARD_CALL_ID: &str = "guarded";
const PASSING_GUARD: &str = "caudra.api.register_tool_guard(function() end)";
const NO_GUARD: &str = "local _ = 1";
const NIL_TEXT: &str = "nil";
const NESTED_TOOL: &str = "nested_echo";

fn deny_echo_guard() -> String {
    format!(
        r#"caudra.api.register_tool_guard(function(call)
            if call.tool == "{ECHO_TOOL}" then
                return {{ decision = "deny", reason = "{GUARD_REASON}" }}
            end
        end)"#
    )
}

fn guard_denial(plugin: &str, reason: &str) -> String {
    format!("{TOOL_GUARD_DENIED_PREFIX} {plugin}: {reason}")
}

/// A host with the echo tool, and a context whose permissions allow every call once the host's
/// tool guards let it through.
fn guarded_host() -> (Arc<ToolRegistry>, PluginHost, ToolContext) {
    let reg = fresh_registry();
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    host.load_source("echo_plugin", ECHO_PLUGIN).unwrap();
    let mut ctx = stub_ctx(&AgentMode::Build);
    ctx.registry = Arc::clone(&reg);
    ctx.permissions = Arc::new(PermissionManager::new_nonpersistent(
        PermissionsConfig {
            default: DefaultEffect::Allow,
            ..Default::default()
        },
        GUARD_CWD.into(),
        host.plugin_rules(),
    ));
    (reg, host, ctx)
}

fn dispatch(reg: &ToolRegistry, ctx: &ToolContext, name: &str, input: Value) -> ToolDoneEvent {
    smol::block_on(tool_dispatch::run(
        reg,
        None,
        GUARD_CALL_ID.into(),
        name,
        &input,
        ctx,
        Emit::Silent,
    ))
}

fn echo(reg: &ToolRegistry, ctx: &ToolContext) -> ToolDoneEvent {
    dispatch(reg, ctx, ECHO_TOOL, json!({ "msg": ECHO_MSG }))
}

#[test]
fn a_tool_guard_denies_with_its_reason_and_passes_with_nil() {
    let (reg, host, ctx) = guarded_host();
    host.load_source(GUARD_PLUGIN, &deny_echo_guard()).unwrap();

    let done = echo(&reg, &ctx);
    assert!(done.is_error);
    assert_eq!(
        done.output.as_text(),
        guard_denial(GUARD_PLUGIN, GUARD_REASON)
    );

    host.load_source(GUARD_PLUGIN, PASSING_GUARD).unwrap();
    let done = echo(&reg, &ctx);
    assert!(!done.is_error, "{}", done.output.as_text());
    assert_eq!(done.output.as_text(), ECHO_MSG);
}

#[test_case::test_case(r#"error("boom")"#, GUARD_FAILED ; "raises")]
#[test_case::test_case(r#"return "deny""#, INVALID_VERDICT ; "returns_a_string")]
#[test_case::test_case(r#"return { decision = "allow" }"#, INVALID_VERDICT ; "returns_an_allow")]
#[test_case::test_case(r#"return { decision = "deny" }"#, NO_REASON ; "denies_without_a_reason")]
fn a_tool_guard_that_misbehaves_denies(body: &str, reason: &str) {
    let (reg, host, ctx) = guarded_host();
    let src = format!("caudra.api.register_tool_guard(function() {body} end)");
    host.load_source(GUARD_PLUGIN, &src).unwrap();

    let done = echo(&reg, &ctx);
    assert!(done.is_error);
    assert!(
        done.output
            .as_text()
            .starts_with(&guard_denial(GUARD_PLUGIN, reason)),
        "{}",
        done.output.as_text()
    );
}

/// A guard that never answers denies the call, and the host still serves what comes after it.
#[test_case::test_case("while true do end" ; "busy_loop")]
#[test_case::test_case("caudra.async.await(1, function(_cb) end)" ; "parked_await")]
fn a_tool_guard_that_never_answers_denies_without_hanging_the_host(body: &str) {
    let (reg, host, ctx) = guarded_host();
    let src = format!("caudra.api.register_tool_guard(function() {body} end)");
    host.load_source(GUARD_PLUGIN, &src).unwrap();

    let done = echo(&reg, &ctx);
    assert!(done.is_error);
    assert!(
        done.output.as_text().starts_with(TOOL_GUARD_DENIED_PREFIX),
        "{}",
        done.output.as_text()
    );

    host.load_source(GUARD_PLUGIN, PASSING_GUARD).unwrap();
    let done = echo(&reg, &ctx);
    assert_eq!(done.output.as_text(), ECHO_MSG);
}

#[test_case::test_case(true ; "reload")]
#[test_case::test_case(false ; "unload")]
fn dropping_a_plugin_drops_its_tool_guards(reload: bool) {
    let (reg, host, ctx) = guarded_host();
    host.load_source(GUARD_PLUGIN, &deny_echo_guard()).unwrap();
    assert!(echo(&reg, &ctx).is_error);

    match reload {
        true => host.load_source(GUARD_PLUGIN, NO_GUARD).unwrap(),
        false => host.unload(GUARD_PLUGIN).unwrap(),
    }
    assert_eq!(echo(&reg, &ctx).output.as_text(), ECHO_MSG);
}

#[test]
fn a_tool_guard_sees_the_call_and_who_makes_it() {
    let (reg, host, mut ctx) = guarded_host();
    let src = r#"caudra.api.register_tool_guard(function(call)
        return {
            decision = "deny",
            reason = table.concat({
                call.tool, call.input.msg, call.model, call.audience, call.mode,
                call.session_id, tostring(call.called_as),
            }, "|"),
        }
    end)"#;
    host.load_source(GUARD_PLUGIN, src).unwrap();
    let session = SessionRef::generate();
    ctx.session_id = Some(session.clone());
    ctx.audience = ToolAudience::MAIN;

    let done = echo(&reg, &ctx);
    let seen = [
        ECHO_TOOL,
        ECHO_MSG,
        &ctx.model.spec(),
        ToolAudience::MAIN.name().unwrap(),
        AgentMode::Build.name(),
        session.as_str(),
        NIL_TEXT,
    ]
    .join("|");
    assert_eq!(done.output.as_text(), guard_denial(GUARD_PLUGIN, &seen));
}

/// Any guard's denial wins, whichever plugin's guard runs first.
#[test_case::test_case("a_pass", "b_deny" ; "denial_runs_last")]
#[test_case::test_case("b_pass", "a_deny" ; "denial_runs_first")]
fn one_denying_tool_guard_denies(passing: &str, denying: &str) {
    let (reg, host, ctx) = guarded_host();
    host.load_source(passing, PASSING_GUARD).unwrap();
    host.load_source(denying, &deny_echo_guard()).unwrap();

    let done = echo(&reg, &ctx);
    assert_eq!(done.output.as_text(), guard_denial(denying, GUARD_REASON));
}

/// A Lua tool's own tool call is guarded while that tool waits for it, without either waiting
/// for the other.
#[test]
fn a_tool_guard_judges_a_call_a_lua_tool_makes() {
    let (reg, host, ctx) = guarded_host();
    host.load_source(GUARD_PLUGIN, &deny_echo_guard()).unwrap();
    let src = format!(
        r#"caudra.api.register_tool({{
            name = "{NESTED_TOOL}",
            description = "calls echo",
            schema = {MINIMAL_SCHEMA},
            handler = function(_, ctx)
                local out, err = caudra.agent.call_tool(ctx, "{ECHO_TOOL}", {{ msg = "{ECHO_MSG}" }})
                return err or out
            end,
        }})"#
    );
    host.load_source("nested_plugin", &src).unwrap();

    let done = dispatch(&reg, &ctx, NESTED_TOOL, json!({}));
    assert_eq!(
        done.output.as_text(),
        guard_denial(GUARD_PLUGIN, GUARD_REASON)
    );
}

const SUBMIT_PLUGIN: &str = "notes";
const SUBMIT_OTHER_PLUGIN: &str = "other";
const SUBMIT_TEXT: &str = "when is the release?";
const SUBMIT_CONTEXT: &str = "The release is on Friday.";
const SUBMIT_MODEL: &str = "anthropic/claude";
const NO_SUBMIT: &str = "local _ = 1";

fn submit_prompt(session: &SessionRef) -> SubmittedPrompt {
    SubmittedPrompt {
        text: SUBMIT_TEXT.to_owned(),
        queued: true,
        model: SUBMIT_MODEL.to_owned(),
        mode: AgentMode::ReadOnly.name(),
        audience: ToolAudience::MAIN.name(),
        session_id: Some(session.as_str().to_owned()),
        dir: None,
    }
}

fn submit(host: &PluginHost) -> Vec<PluginContext> {
    let hook = host
        .plugin_rules()
        .prompt_submit()
        .expect("the host installs its prompt submit hook");
    smol::block_on(hook.run(submit_prompt(&SessionRef::generate())))
}

fn attaching(text: &str) -> String {
    format!(r#"caudra.api.register_prompt_submit(function() return {{ context = "{text}" }} end)"#)
}

fn plugin_context(plugin: &str, text: &str) -> PluginContext {
    PluginContext {
        plugin: plugin.into(),
        text: text.to_owned(),
    }
}

#[test]
fn a_prompt_submit_hook_sees_the_message_and_attaches_context() {
    let host = PluginHost::new(fresh_registry()).unwrap();
    let src = r#"caudra.api.register_prompt_submit(function(msg, ctx)
        return {
            context = table.concat({
                msg.text, tostring(msg.queued), ctx.session_id, ctx.model, ctx.mode, ctx.audience,
            }, "|"),
        }
    end)"#;
    host.load_source(SUBMIT_PLUGIN, src).unwrap();
    let session = SessionRef::generate();
    let hook = host.plugin_rules().prompt_submit().unwrap();

    let contexts = smol::block_on(hook.run(submit_prompt(&session)));

    let seen = [
        SUBMIT_TEXT,
        "true",
        session.as_str(),
        SUBMIT_MODEL,
        AgentMode::ReadOnly.name(),
        ToolAudience::MAIN.name().unwrap(),
    ]
    .join("|");
    assert_eq!(contexts, [plugin_context(SUBMIT_PLUGIN, &seen)]);
}

/// A hook that attaches nothing, fails, or never answers leaves out only its own context.
#[test_case::test_case("return nil" ; "returns_nil")]
#[test_case::test_case("return {}" ; "returns_an_empty_table")]
#[test_case::test_case(r#"error("boom")"# ; "raises")]
#[test_case::test_case(r#"return "notes""# ; "returns_a_string")]
#[test_case::test_case("return { context = 1 }" ; "returns_a_number")]
#[test_case::test_case("caudra.async.await(1, function(_cb) end)" ; "parked_await")]
fn a_prompt_submit_hook_that_attaches_nothing_leaves_the_others(body: &str) {
    let host = PluginHost::new(fresh_registry()).unwrap();
    let src = format!("caudra.api.register_prompt_submit(function() {body} end)");
    host.load_source(SUBMIT_PLUGIN, &src).unwrap();
    host.load_source(SUBMIT_OTHER_PLUGIN, &attaching(SUBMIT_CONTEXT))
        .unwrap();

    assert_eq!(
        submit(&host),
        [plugin_context(SUBMIT_OTHER_PLUGIN, SUBMIT_CONTEXT)]
    );
}

#[test]
fn a_busy_prompt_submit_hook_attaches_nothing_without_hanging_the_host() {
    let host = PluginHost::new(fresh_registry()).unwrap();
    let src = "caudra.api.register_prompt_submit(function() while true do end end)";
    host.load_source(SUBMIT_PLUGIN, src).unwrap();

    assert!(submit(&host).is_empty());

    host.load_source(SUBMIT_PLUGIN, &attaching(SUBMIT_CONTEXT))
        .unwrap();
    assert_eq!(
        submit(&host),
        [plugin_context(SUBMIT_PLUGIN, SUBMIT_CONTEXT)]
    );
}

#[test_case::test_case(true ; "reload")]
#[test_case::test_case(false ; "unload")]
fn dropping_a_plugin_drops_its_prompt_submit_hooks(reload: bool) {
    let host = PluginHost::new(fresh_registry()).unwrap();
    let hook = host.plugin_rules().prompt_submit().unwrap();
    assert!(!hook.is_active());
    host.load_source(SUBMIT_PLUGIN, &attaching(SUBMIT_CONTEXT))
        .unwrap();
    assert!(hook.is_active());

    match reload {
        true => host.load_source(SUBMIT_PLUGIN, NO_SUBMIT).unwrap(),
        false => host.unload(SUBMIT_PLUGIN).unwrap(),
    }

    assert!(!hook.is_active());
    assert!(submit(&host).is_empty());
}

#[test]
fn a_prompt_submit_hook_resolves_paths_in_the_sessions_directory() {
    let host = PluginHost::new(fresh_registry()).unwrap();
    let src = r#"caudra.api.register_prompt_submit(function()
        return { context = caudra.fs.abspath("notes.md") }
    end)"#;
    host.load_source(SUBMIT_PLUGIN, src).unwrap();
    let hook = host.plugin_rules().prompt_submit().unwrap();
    let prompt = SubmittedPrompt {
        dir: Some(GUARD_CWD.into()),
        ..submit_prompt(&SessionRef::generate())
    };

    let contexts = smol::block_on(hook.run(prompt));

    let expected = Path::new(GUARD_CWD).join("notes.md");
    assert_eq!(
        contexts,
        [plugin_context(SUBMIT_PLUGIN, expected.to_str().unwrap())]
    );
}
