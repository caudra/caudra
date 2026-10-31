use caudra_agent::CancelToken;
use caudra_agent::code::js::JsRunner;
use caudra_agent::code::output::CodeOutcome;
use caudra_agent::code::runner::{
    self as script_runner, ReplLease, ReplSlot, ScriptCall, ScriptHost, ScriptInvocation,
    ScriptRun, ScriptRunner, ScriptStatus,
};
use caudra_agent::tools::native::code::CodeTool;
use caudra_agent::tools::{CODE_TOOL_NAME, Tool, ToolRegistry, cli_tool_ctx};
use caudra_agent::types::ToolOutput;
use caudra_workcell::WorkcellHost;
use serde_json::{Value, json};
use std::sync::Arc;
use tempfile::TempDir;

const CODE: &str = "console.log('summing');\nreturn [1, 2, 3, 4].reduce((sum, n) => sum + n, 0);";
const EXPECTED_RESULT: &str = "10";
const EXPECTED_STDOUT: &str = "summing\n";
const NAMESPACE: &str = "srv";
const TEXT_ARG: &str = "text";
const ECHOED: &str = "hi";
const DECLARATIONS: &str =
    "declare const srv: { echo(options: { text: string }): Promise<string> };\n";
const SNIPPET: &str = "return await srv.echo({text: 'hi'});";

/// Plain computation runs through the `code` tool on the embedded JavaScript runtime, and
/// Workcell's own isolated `code` is not registered in its place.
#[cfg_attr(test, test)]
pub fn production_host_computes_through_the_code_tool_with_the_embedded_worker() {
    let root = TempDir::new().expect("tempdir");
    let host = WorkcellHost::new(root.path(), None).expect("Workcell host");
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
pub fn production_host_runs_mcp_snippets_with_the_embedded_worker() {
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
