#[cfg(all(test, caudra_dev_dylib))]
extern crate dev_dylib;

use caudra_agent::CancelToken;
use caudra_agent::code::js::JsRunner;
use caudra_agent::code::output::{CodeOutcome, CodeOutput};
use caudra_agent::code::runner::{
    self as script_runner, ReplLease, ReplSlot, ScriptCall, ScriptHost, ScriptInvocation,
    ScriptRun, ScriptRunner, ScriptStatus,
};
#[cfg(all(test, debug_assertions))]
use caudra_agent::code::sheet::engine;
use caudra_agent::tools::native as native_tools;
use caudra_agent::tools::native::code::CodeTool;
use caudra_agent::tools::native::computer::wire::{AgentCall, AgentReply, AgentRequest, ExecReply};
use caudra_agent::tools::native::computer::{self, Answer, ComputerReach};
use caudra_agent::tools::{CODE_TOOL_NAME, Tool, ToolRegistry, cli_tool_ctx};
use caudra_agent::types::ToolOutput;
use caudra_storage::StateDir;
use caudra_storage::tool_outputs::ToolOutputStore;
use caudra_workcell::WorkcellHost;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use tempfile::TempDir;
use workcell::shell::RenderedStream;

const CODE: &str = "console.log('summing');\nreturn [1, 2, 3, 4].reduce((sum, n) => sum + n, 0);";
const EXPECTED_RESULT: &str = "10";
const EXPECTED_STDOUT: &str = "summing\n";
const NAMESPACE: &str = "srv";
const TEXT_ARG: &str = "text";
const ECHOED: &str = "hi";
const DECLARATIONS: &str =
    "declare const srv: { echo(options: { text: string }): Promise<string> };\n";
const SNIPPET: &str = "return await srv.echo({text: 'hi'});";
const SHEET_SNIPPET: &str = r#"const book = await sheet.create("budget.xlsx", { sheets: ["Q1"] });
await sheet.write(book, "Q1!A1", "Item,Cost\nRent,1200\nFood,300\nTotal,=SUM(B2:B3)");
const read = await sheet.read(book, "Q1!B4");
return read.values[0][0];"#;
const SHEET_TOTAL: &str = "1500";
const DRAWING_FILE: &str = "flow.excalidraw";
const DRAWING_SNIPPET: &str = r#"await drawing.create("flow.excalidraw", { elements: [
  { type: "rectangle", id: "a", x: 0, y: 0, width: 120, height: 60, label: { text: "Start" } },
  { type: "rectangle", id: "b", x: 300, y: 0, width: 120, height: 60, label: { text: "End" } },
] });
await drawing.add("flow.excalidraw", [{ type: "arrow", id: "ab", x: 120, y: 30, points: [[0, 0], [180, 0]], start: { id: "a" }, end: { id: "b" } }]);
const [arrow] = (await drawing.read("flow.excalidraw", { ids: ["ab"] })).elements;
return arrow.start === "a" && arrow.end === "b";"#;
const DRAWING_BOUND: &str = "true";
const STATE_DIR: &str = "state";
const COMPUTER_STDOUT: &str = "hi\n";
const COMPUTER_SNIPPET: &str = r#"const run = await computer.exec("box", "echo hi");
return run.exit_code === 0 && run.output.includes("\nhi\n");"#;
const COMPUTER_RAN: &str = "true";
const TIMEOUT_THROWN: &str = "true";
const TIMED_OUT_SNIPPET: &str = r#"try {
  await computer.exec("box", "sleep 900");
  return "ran";
} catch (error) {
  return error.code === "timeout";
}"#;
const COMPUTER_ID: &str = "0f3c9a52";
const COMPUTER_IMAGE: &str = "ubuntu";
const COMPUTER_NETWORK: &str = "public";

/// Plain computation runs through the `code` tool on the embedded JavaScript runtime, and
/// Workcell's own isolated `code` is not registered in its place.
#[cfg_attr(test, test)]
pub fn production_host_computes_through_the_code_tool_with_the_embedded_runtime() {
    let root = TempDir::new().expect("tempdir");
    let host = WorkcellHost::new(root.path()).expect("Workcell host");
    assert!(host.warnings().is_empty(), "{:?}", host.warnings());
    let registry = ToolRegistry::new();
    host.register(&registry).expect("Workcell registration");
    assert!(registry.get(CODE_TOOL_NAME).is_none());
    script_runner::install(Arc::new(JsRunner::default()));
    drop(host);

    let ctx = cli_tool_ctx(root.path());
    let invocation = CodeTool
        .parse(&json!({"code": CODE}))
        .expect("valid code input");
    let result = smol::block_on(invocation.execute(&ctx));

    assert!(!result.is_error, "{:?}", result.model_output);
    let Ok(ToolOutput::Code(output)) = result.output else {
        panic!("a code card, got {:?}", result.output);
    };
    assert_eq!(output.outcome, CodeOutcome::Completed);
    assert_eq!(output.result.as_deref(), Some(EXPECTED_RESULT));
    assert_eq!(output.stdout, EXPECTED_STDOUT);
}

/// Runs `snippet` through the `code` tool with Caudra's native tools registered and a state
/// directory under `root`, as a hosted module such as `sheet` or `drawing` needs.
fn run_with_native_tools(root: &Path, snippet: &str) -> CodeOutput {
    script_runner::install(Arc::new(JsRunner::default()));
    let registry = ToolRegistry::new();
    native_tools::register(&registry).expect("native registration");
    let mut ctx = cli_tool_ctx(root);
    ctx.registry = Arc::new(registry);
    ctx.tool_output_store = Some(Arc::new(ToolOutputStore::new(StateDir::from_path(
        root.join(STATE_DIR),
    ))));
    let invocation = CodeTool
        .parse(&json!({"code": snippet}))
        .expect("valid code input");
    let result = smol::block_on(invocation.execute(&ctx));

    let Ok(ToolOutput::Code(output)) = result.output else {
        panic!("a code card, got {:?}", result.output);
    };
    assert_eq!(output.outcome, CodeOutcome::Completed, "{output:?}");
    output
}

/// A `sheet` snippet creates a workbook, writes a formula, and reads back the value IronCalc
/// computed, through the `code` tool and the hosted `sheet` tool on the embedded runtime. The
/// smoke binary computes in its sheet engine's process, and this test binary, which is none,
/// computes itself.
#[cfg_attr(test, test)]
pub fn production_host_computes_a_sheet_through_the_code_tool() {
    #[cfg(all(test, debug_assertions))]
    engine::run_in_process();
    let root = TempDir::new().expect("tempdir");
    let output = run_with_native_tools(root.path(), SHEET_SNIPPET);
    assert_eq!(output.result.as_deref(), Some(SHEET_TOTAL), "{output:?}");
    assert!(root.path().join("budget.xlsx").exists());
}

/// A `drawing` snippet creates a drawing, binds an arrow between its boxes, and reads the binding
/// back, through the `code` tool and the hosted `drawing` tool on the embedded runtime.
#[cfg_attr(test, test)]
pub fn production_host_draws_through_the_code_tool() {
    let root = TempDir::new().expect("tempdir");
    let output = run_with_native_tools(root.path(), DRAWING_SNIPPET);
    assert_eq!(output.result.as_deref(), Some(DRAWING_BOUND), "{output:?}");
    assert!(root.path().join(DRAWING_FILE).exists());
}

/// A `caudra serve` with one computer, whose every command ends as its reply says.
struct Computers(ExecReply);

impl ComputerReach for Computers {
    fn call(&self, call: AgentCall) -> Answer {
        let reply = match call.request {
            AgentRequest::Get { name } => {
                json!({"id": COMPUTER_ID, "name": name, "image": COMPUTER_IMAGE, "network": COMPUTER_NETWORK})
            }
            _ => json!(self.0),
        };
        Box::pin(async move { AgentReply::Ok(reply) })
    }

    fn unavailable(&self) -> Option<String> {
        None
    }
}

/// A `computer.exec` snippet reaches the server and answers the command's exit code and output,
/// through the `code` tool and the hosted `computer` tool on the embedded runtime.
#[cfg_attr(test, test)]
pub fn production_host_runs_a_command_in_a_computer_through_the_code_tool() {
    computer::install(Arc::new(Computers(printed())));
    let root = TempDir::new().expect("tempdir");
    let output = run_with_native_tools(root.path(), COMPUTER_SNIPPET);
    assert_eq!(output.result.as_deref(), Some(COMPUTER_RAN), "{output:?}");
}

/// A command that prints [`COMPUTER_STDOUT`] and exits 0.
fn printed() -> ExecReply {
    ExecReply {
        stdout: RenderedStream {
            text: COMPUTER_STDOUT.to_owned(),
            truncated: false,
            redraws: 0,
        },
        stdout_utf8_bytes: COMPUTER_STDOUT.len() as u64,
        exit_code: Some(0),
        ..ExecReply::default()
    }
}

/// A `computer.exec` whose command ran out of time throws with the code `timeout`, as `shell`
/// does in a snippet.
#[cfg_attr(test, test)]
pub fn production_host_throws_when_a_command_in_a_computer_times_out() {
    let timed_out = ExecReply {
        timed_out: true,
        exit_code: None,
        ..printed()
    };
    computer::install(Arc::new(Computers(timed_out)));
    let root = TempDir::new().expect("tempdir");
    let output = run_with_native_tools(root.path(), TIMED_OUT_SNIPPET);
    assert_eq!(output.result.as_deref(), Some(TIMEOUT_THROWN), "{output:?}");
}

struct Echo;

impl ScriptHost for Echo {
    fn call(&self, call: ScriptCall) -> ScriptInvocation {
        let text = call
            .args
            .first()
            .and_then(|options| options.get(TEXT_ARG))
            .cloned()
            .unwrap_or(Value::Null);
        ScriptInvocation::Deferred(Box::pin(async move { Ok(text) }))
    }

    fn declarations(&self) -> String {
        DECLARATIONS.to_owned()
    }

    fn namespaces(&self) -> Vec<String> {
        vec![NAMESPACE.to_owned()]
    }
}

/// A snippet's host call reaches the host and its answer settles the awaited promise.
#[cfg_attr(test, test)]
pub fn production_host_runs_mcp_snippets_with_the_embedded_runtime() {
    let repl = ReplSlot::shared(false);
    let outcome = smol::block_on(async {
        JsRunner::default()
            .run(ScriptRun {
                code: SNIPPET.to_owned(),
                host: Arc::new(Echo),
                state: ReplLease::acquire(&repl).await,
                cancel: CancelToken::none(),
                reset: false,
                timeout: None,
                record: None,
            })
            .await
    });

    let output = outcome.output.expect("the snippet ran");
    assert_eq!(output.status, ScriptStatus::Completed, "{output:?}");
    assert_eq!(output.result, json!(ECHOED));
}
