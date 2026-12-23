//! `code`: one fixed tool that runs JavaScript or TypeScript in an isolated runtime. Whatever it reaches beyond
//! the language, MCP servers among it, reaches the model as reminders, so connecting,
//! reconnecting or reconfiguring a server never changes the request's tool array.

use std::borrow::Cow;
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use serde_json::Value;

use crate::code::module::ModuleDoc;
use crate::code::{CODE_LANGUAGE, MODULE_DOCS, gateway};
use crate::mcp::code::module::DOC as MCP_DOC;
use crate::tools::registry::{
    ExecFuture, HeaderFuture, HeaderResult, ParseError, Tool, ToolEffect, ToolExecResult,
    ToolInvocation,
};
use crate::tools::schema::{ParamKind, ParamSchema, Property, to_json_schema, validate};
use crate::tools::{CODE_TOOL_NAME, DescriptionContext, ToolContext};
use crate::types::{ToolInput, ToolOutput};

const SNIPPETS: &str = "Run JavaScript or TypeScript in an isolated runtime: compute, reshape data, and reach what the session connects it to.

- A snippet is the body of an async function: `return` gives the result, `console.log` prints, and `await` works anywhere. Filter and summarise in the snippet, and return only what you need.
- Values cross as JSON. Integers above 2^53 - 1 arrive as decimal strings.
- Variables last for one run. `store(key, value)` keeps a JSON value for later runs and `load(key)` reads it back. `reset: true` clears them.";
const MODULES: &str = "- Modules are namespaces of async calls that reach beyond the runtime:";
const CALLS: &str = "- A call takes its positional arguments, then one options object: `history.search(\"flaky test\", { scope: \"all\" })`.";
const SERVER_CALLS: &str =
    "- Call a server's tool with one object: `await <server>.<tool>({ ... })`.";
const CONCURRENCY: &str =
    " A call starts when it is made, so `await Promise.all([a(), b()])` runs calls together.";
const HELP: &str = "- `await help()` lists the modules and what this session can reach now. Before using a module, read `help(\"<module>\")` for its calls, or `help(\"<module>.<call>\")` for one call's full reference; an MCP server's name works the same way. A call marked to read `help(...)` first throws its reference until this agent reads it.";
const READ_FIRST_LEAD: &str = ". Before the first ";
const READ_FIRST_JOIN: &str = " or ";
const READ_FIRST_HELP: &str = ", read ";
const FAILURES: &str = "- A failed call throws an `Error` and a refused one a `PermissionError`, each with a `code`. `withTimeout(seconds, () => call)` cancels, after `seconds`, the calls its function starts before its first `await`, with code `\"timeout\"`. Calls that ran before a failure keep their effects.";
const SANDBOX: &str = "- The runtime has the ES2022 built-ins and no Node or browser API: no filesystem, network, timers or sleep. A snippet that fails its type check never runs.";
/// The description in reading order: each module's one-line summary, then how to load the rest.
/// Nothing here depends on what the session connects, so the tool array stays cache-stable.
pub static DESCRIPTION: LazyLock<String> = LazyLock::new(|| describe(MODULE_DOCS, CALLS));
static MCP_DESCRIPTION: LazyLock<String> = LazyLock::new(|| describe(&[&MCP_DOC], SERVER_CALLS));

fn describe(docs: &[&ModuleDoc], calls: &str) -> String {
    let modules = docs
        .iter()
        .map(|doc| format!("  - {}{}", doc.summary, read_first_note(doc)));
    [SNIPPETS.to_owned(), MODULES.to_owned()]
        .into_iter()
        .chain(modules)
        .chain([format!("{calls}{CONCURRENCY}")])
        .chain([HELP, FAILURES, SANDBOX].map(str::to_owned))
        .collect::<Vec<_>>()
        .join("\n")
}

/// `. Before the first `image.generate`, read `help("image")`.`: what a module line adds when some
/// of its calls need their reference first, which `help("<module>")` shows in full.
fn read_first_note(doc: &ModuleDoc) -> String {
    let calls: Vec<String> = doc
        .read_first()
        .map(|member| format!("`{}`", doc.qualified(member)))
        .collect();
    match calls.is_empty() {
        true => String::new(),
        false => format!(
            "{READ_FIRST_LEAD}{}{READ_FIRST_HELP}`help(\"{}\")`.",
            calls.join(READ_FIRST_JOIN),
            doc.namespace
        ),
    }
}

static PERMISSION_CONTRACT: LazyLock<String> =
    LazyLock::new(|| super::permission_contract(&CodeTool, ToolEffect::Orchestrator));

/// The identity the `code` tool registers under, which the calls its snippets make ask as.
pub fn permission_contract() -> &'static str {
    &PERMISSION_CONTRACT
}

pub(crate) const CODE_FIELD: &str = "code";
const RESET_FIELD: &str = "reset";
pub(crate) const TIMEOUT_FIELD: &str = "timeoutSec";
const DEFAULT_TIMEOUT_SECS: u64 = 120;
const MAX_TIMEOUT_SECS: u64 = 3600;
const ONE_LINE: &str = "1 line";
const LINES: &str = "lines";

static CODE_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "JavaScript or TypeScript to run as the body of an async function. `return` gives the result",
};
static RESET_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::Bool,
    description: "Clear the values `store()` kept before running",
};
static TIMEOUT_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::Integer,
    description: "Wall-clock deadline in seconds for the whole run, waits and calls included: 1 to 3600, default 120",
};
static PROPERTIES: &[Property] = &[
    (CODE_FIELD, &CODE_PARAM, true, &[]),
    (RESET_FIELD, &RESET_PARAM, false, &[]),
    (TIMEOUT_FIELD, &TIMEOUT_PARAM, false, &[]),
];
static SCHEMA: ParamSchema = ParamSchema::Object {
    properties: PROPERTIES,
    description: "",
    reject_unknown: true,
};

pub struct CodeTool;

impl Tool for CodeTool {
    fn name(&self) -> &str {
        CODE_TOOL_NAME
    }

    fn description(&self, _ctx: &DescriptionContext) -> Cow<'_, str> {
        Cow::Borrowed(DESCRIPTION.as_str())
    }

    fn schema(&self) -> Value {
        to_json_schema(&SCHEMA)
    }

    fn parse(&self, input: &Value) -> Result<Box<dyn ToolInvocation>, ParseError> {
        Ok(Box::new(CodeRun::parse(input, Reach::Session)?))
    }
}

/// `code` for a session that reaches nothing but the MCP servers its user picked.
pub struct McpCodeTool;

impl Tool for McpCodeTool {
    fn name(&self) -> &str {
        CODE_TOOL_NAME
    }

    fn description(&self, _ctx: &DescriptionContext) -> Cow<'_, str> {
        Cow::Borrowed(MCP_DESCRIPTION.as_str())
    }

    fn schema(&self) -> Value {
        to_json_schema(&SCHEMA)
    }

    fn parse(&self, input: &Value) -> Result<Box<dyn ToolInvocation>, ParseError> {
        Ok(Box::new(CodeRun::parse(input, Reach::McpServers)?))
    }
}

fn parse_timeout(value: Option<&Value>) -> Result<Duration, ParseError> {
    let Some(value) = value else {
        return Ok(Duration::from_secs(DEFAULT_TIMEOUT_SECS));
    };
    value
        .as_u64()
        .filter(|secs| (1..=MAX_TIMEOUT_SECS).contains(secs))
        .map(Duration::from_secs)
        .ok_or_else(|| {
            ParseError::custom(format!(
                "{TIMEOUT_FIELD} must be a whole number of seconds from 1 to {MAX_TIMEOUT_SECS}, got {value}"
            ))
        })
}

/// The modules a run has.
#[derive(Clone, Copy)]
enum Reach {
    Session,
    McpServers,
}

struct CodeRun {
    code: String,
    reset: bool,
    timeout: Duration,
    reach: Reach,
}

impl CodeRun {
    fn parse(input: &Value, reach: Reach) -> Result<Self, ParseError> {
        let input = validate(&SCHEMA, input.clone())?;
        let code = input
            .get(CODE_FIELD)
            .and_then(Value::as_str)
            .filter(|code| !code.trim().is_empty())
            .ok_or_else(|| ParseError::custom(format!("{CODE_FIELD} is required")))?
            .to_owned();
        let reset = input
            .get(RESET_FIELD)
            .and_then(Value::as_bool)
            .unwrap_or_default();
        Ok(Self {
            code,
            reset,
            timeout: parse_timeout(input.get(TIMEOUT_FIELD))?,
            reach,
        })
    }
}

impl ToolInvocation for CodeRun {
    fn start_header(&self, _root: &Path) -> HeaderFuture {
        let header = match self.code.lines().count() {
            1 => ONE_LINE.to_owned(),
            count => format!("{count} {LINES}"),
        };
        HeaderFuture::Ready(HeaderResult::plain(header))
    }

    fn start_input(&self) -> Option<ToolInput> {
        Some(ToolInput::Code {
            language: CODE_LANGUAGE.to_owned(),
            code: self.code.clone(),
        })
    }

    /// Registered as an orchestrator, so plan and read-only modes keep it: each call it makes is
    /// judged on its own, and the gateway records the run once a call could change files.
    fn execute<'a>(self: Box<Self>, ctx: &'a ToolContext) -> ExecFuture<'a> {
        Box::pin(async move {
            let Self {
                code,
                reset,
                timeout,
                reach,
            } = *self;
            let output = match reach {
                Reach::Session => gateway::run(ctx, code, reset, timeout).await,
                Reach::McpServers => gateway::run_mcp(ctx, code, reset, timeout).await,
            };
            let model_text = output.model_text();
            let told = output.told();
            let failure = output.outcome.failure();
            let result = ToolExecResult::from(Ok(ToolOutput::Code(output)))
                .with_model_output(Some(model_text))
                .with_model_suffix(told);
            match failure {
                Some(failure) => result.with_failure(failure),
                None => result,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use caudra_providers::estimate_tokens;
    use serde_json::json;
    use test_case::test_case;

    use super::*;
    use crate::code::pstack;

    const SNIPPET: &str = "return 1";
    /// What the always-loaded description may cost; the rest of every module loads with `help()`.
    const DESCRIPTION_TOKENS: usize = 1_000;
    const SUMMARY_CHARS: usize = 140;
    const SUMMARY_KEYWORDS: &str = "; ";
    const HELP_CALL: &str = "help(";

    #[test]
    fn the_description_lists_every_module_within_its_budget() {
        for doc in MODULE_DOCS {
            assert!(DESCRIPTION.contains(doc.summary), "{}", doc.namespace);
        }
        let tokens = estimate_tokens(&DESCRIPTION) as usize;
        assert!(tokens <= DESCRIPTION_TOKENS, "{tokens}");
    }

    #[test]
    fn a_session_with_only_mcp_servers_is_told_of_no_other_module() {
        assert!(MCP_DESCRIPTION.contains(MCP_DOC.summary));
        for doc in MODULE_DOCS {
            if doc.namespace != MCP_DOC.namespace {
                let call = format!("`{}", doc.namespace);
                assert!(!MCP_DESCRIPTION.contains(&call), "{}", doc.namespace);
            }
        }
    }

    /// Every module documents both layers, and no two share a namespace. A summary is an index
    /// line, what the module is for and then its keywords, never how to call it.
    #[test]
    fn every_module_documents_itself_in_both_layers() {
        let mut namespaces = HashSet::new();
        for doc in MODULE_DOCS.iter().copied().chain([&pstack::DOC]) {
            assert!(namespaces.insert(doc.namespace), "{}", doc.namespace);
            assert!(doc.summary.len() <= SUMMARY_CHARS, "{}", doc.namespace);
            assert!(doc.summary.starts_with(&format!("`{}`: ", doc.namespace)));
            assert_eq!(
                doc.summary.matches(SUMMARY_KEYWORDS).count(),
                1,
                "{}",
                doc.namespace
            );
            assert!(
                !doc.summary.contains(&format!("{}.", doc.namespace))
                    && !doc.summary.contains(HELP_CALL),
                "{}",
                doc.namespace
            );
            assert!(
                !doc.page.is_empty() && !doc.members.is_empty(),
                "{}",
                doc.namespace
            );
            for member in doc.members {
                assert!(
                    member.signature().starts_with(&format!("{}(", member.name))
                        && !member.page.is_empty(),
                    "{}.{}",
                    doc.namespace,
                    member.name
                );
            }
        }
    }

    /// Exactly the calls whose reference must be read first are named in the description, which
    /// says to read their module's help.
    #[test]
    fn the_description_names_the_calls_to_read_help_for_first() {
        let marked: Vec<String> = MODULE_DOCS
            .iter()
            .flat_map(|doc| doc.read_first().map(|member| doc.qualified(member)))
            .collect();

        assert_eq!(
            marked,
            [
                "history.search",
                "history.read",
                "messaging.publish",
                "messaging.commission",
                "image.generate",
                "render.html",
                "render.svg",
                "render.chart",
                "render.table"
            ]
        );
        for line in [
            "Before the first `history.search` or `history.read`, read `help(\"history\")`.",
            "Before the first `messaging.publish` or `messaging.commission`, read `help(\"messaging\")`.",
            "Before the first `image.generate`, read `help(\"image\")`.",
            "Before the first `render.html` or `render.svg` or `render.chart` or `render.table`, read `help(\"render\")`.",
        ] {
            assert!(DESCRIPTION.contains(line), "{line}");
        }
        assert_eq!(DESCRIPTION.matches(READ_FIRST_LEAD).count(), 4);
    }

    #[test_case(json!(null), Some(DEFAULT_TIMEOUT_SECS) ; "null_means_omitted")]
    #[test_case(json!(1), Some(1) ; "smallest")]
    #[test_case(json!(MAX_TIMEOUT_SECS), Some(MAX_TIMEOUT_SECS) ; "largest")]
    #[test_case(json!(0), None ; "zero_refused")]
    #[test_case(json!(MAX_TIMEOUT_SECS + 1), None ; "past_the_cap_refused")]
    #[test_case(json!(-5), None ; "negative_refused")]
    fn timeout_sec_is_checked_like_shell(timeout: Value, expected: Option<u64>) {
        let parsed = parse_timeout(
            validate(
                &SCHEMA,
                json!({CODE_FIELD: SNIPPET, TIMEOUT_FIELD: timeout}),
            )
            .unwrap()
            .get(TIMEOUT_FIELD),
        );
        assert_eq!(parsed.ok().map(|timeout| timeout.as_secs()), expected);
    }
}
