//! The TypeScript declarations a snippet is checked against: `help`, what the JavaScript runtime's
//! prelude adds, and every namespace a session's modules define, sorted by namespace so the same
//! modules always give the same text.

use std::sync::Arc;

use super::gateway::HELP_DOC;
use super::module::{Declaration, HostModule};
use super::names::{CONSOLE, HELP, LOAD, STORE, WITH_TIMEOUT};
use super::runner::ErrorCode;
use super::types::TS_INDENT;

const CONSOLE_METHODS: &[&str] = &["log", "info", "warn", "error", "debug"];
const VALUES_NOTE: &str =
    "// Values cross as JSON. Integers above 2^53 - 1 arrive as decimal strings.\n";
const HOST_ERROR_NOTE: &str = "// A failed host call rejects with a HostError.\n";
const WITH_TIMEOUT_NOTE: &str = "/** Cancels each host call `start` makes before its first `await` once it has run for\n \
     * `seconds`, and the call rejects with code \"timeout\". Throws a TypeError when `start` makes no\n \
     * call before its first `await`. */\n";

/// One `.d.ts` text for `modules`, the modules one run reaches.
pub fn declarations(modules: &[Arc<dyn HostModule>]) -> String {
    let mut namespaces: Vec<Declaration> = modules
        .iter()
        .flat_map(|module| module.declarations())
        .collect();
    namespaces.sort_by(|left, right| left.namespace.cmp(&right.namespace));
    namespaces.iter().fold(globals(), |text, declaration| {
        text + declaration.text.as_str()
    })
}

fn globals() -> String {
    let console: String = CONSOLE_METHODS
        .iter()
        .map(|method| format!("{TS_INDENT}{method}(...values: unknown[]): void;\n"))
        .collect();
    let codes = ErrorCode::ALL
        .map(|code| format!("\"{}\"", code.as_str()))
        .join(" | ");
    format!(
        "{VALUES_NOTE}\
         declare function {HELP}{};\n\
         declare function {STORE}(key: string, value: unknown): void;\n\
         declare function {LOAD}<T = any>(key: string): T | undefined;\n\
         {WITH_TIMEOUT_NOTE}\
         declare function {WITH_TIMEOUT}<T>(seconds: number, start: () => Promise<T>): Promise<T>;\n\
         declare const {CONSOLE}: {{\n{console}}};\n\
         {HOST_ERROR_NOTE}\
         type HostErrorCode = {codes};\n\
         interface HostError extends Error {{\n\
         {TS_INDENT}code?: HostErrorCode;\n\
         {TS_INDENT}suggestions?: readonly string[];\n\
         }}\n",
        HELP_DOC.typescript()
    )
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, LazyLock};

    use serde_json::{Value, json};
    use test_case::test_case;
    use workcell_js_runtime::{Checker, Diagnostic, Phase, PhaseSink};

    use super::declarations;
    use crate::AgentMode;
    use crate::code::board::BoardModule;
    use crate::code::decide::DecisionsModule;
    use crate::code::embed::EmbeddingsModule;
    use crate::code::gateway::Gateway;
    use crate::code::history::HistoryModule;
    use crate::code::messaging::MessagingModule;
    use crate::code::models::ModelsModule;
    use crate::code::module::HostModule;
    use crate::code::pstack::PstackModule;
    use crate::code::runner::ScriptHost;
    use crate::code::tool_module::ToolModule;
    use crate::code::{hooks, integrations};
    use crate::mcp::code::module::McpModule;
    use crate::mcp::code::view::{ServerState, ServerView, ToolView};
    use crate::mcp::stub_session_replying;
    use crate::tools::test_support::stub_ctx;

    const GITHUB: &str = "github";
    const LINEAR: &str = "linear";
    const LIST_ISSUES: &str = "list_issues";
    const ASSIGNABILITY: u32 = 2322;
    const ARGUMENT: u32 = 2345;
    const EXCESS_PROPERTY: u32 = 2353;
    const ARGUMENT_COUNT: u32 = 2554;

    /// Calls every namespace the way its declarations say, with an MCP server's tools among them.
    const CLEAN: &str = r#"
const page = await history.search("flaky test", { kinds: ["user", "summary"], sort: "newest", limit: 5 });
const item = await history.read(page.hits[0].ref, { around: 2 });
const sessions = await history.sessions({ scope: "all", title: "fix" });
const cards = await board.list({ lane: "Todo", label: "bug", query: "login", archived: false });
const card = await board.create({ title: "Fix login", labels: ["bug"] });
await board.read(card.id);
await board.update(card.id, { revision: card.revision, description: "Reproduce first" });
await board.move(card.id, { lane: "In progress" });
await board.link(card.id);
await board.unlink(card.id);
const peers = await messaging.sessions();
await messaging.send("@reviewer", "ready", { reply_to: "m-1" });
await messaging.publish("build 812 failed", { topic: "ci.failures" });
const stored = await messaging.read({ topic: "ci.*", limit: 5 });
const asked = await messaging.commission("@reviewer", "review PR 42", { key: "pr-42", deadline: "2026-12-01T00:00:00Z" });
const mine = await messaging.commissions();
await messaging.show_commission(asked.commission.id);
await messaging.accept_commission(asked.commission.id);
await messaging.report_commission(asked.commission.id, "halfway", { kind: "question" });
await messaging.complete_commission(asked.commission.id, "merged", { evidence: ["a1b2c3d"] });
await messaging.guide_commission(asked.commission.id, "check the docs too", { interrupt: true });
await messaging.decline_commission(asked.commission.id, "busy");
await messaging.fail_commission(asked.commission.id, "no access");
await messaging.cancel_commission(asked.commission.id, "not needed");
const held = await messaging.work();
await messaging.complete_work("ci.failures/812", { summary: "fixed" });
await Promise.all([messaging.retry_work("ci/1", "flaky"), messaging.fail_work("ci/2", "gone")]);
console.log(peers.sessions, stored, mine.commissions, held.work);
const found = await mcp.search("issues", { server: "github", limit: 3 });
const servers = await mcp.servers();
const resources = await mcp.resources("github");
const resource = await mcp.read_resource("github", "file:///a.md");
const verdict = await decisions.decide({ body: "b" }, [{ type: "predicate", name: "bug", instructions: "A bug?" }], { timeout_ms: 1000 });
const ranked = await decisions.rerank("crash at startup", ["a", { title: "b" }], { top_k: 1, threshold: 0.5 });
const label = await models.structured({ input: { title: "a" }, schema: { type: "object" }, model: "anthropic/claude-haiku-5-5", effort: "low", seed: 1 });
console.log(label.structured_output);
const saved = await image.generate("a fox", "fox.png", { quality: "high", images: ["ref.png"] });
const env = await host.environment();
const armed = await hooks.arm({ name: "nightly", on: [{ kind: "schedule", cron: "0 3 * * *" }, { kind: "idle", after: "10m" }], action: { source: { file: "hooks/nightly.ts" } }, args: { hour: 3 }, limits: { max_per_hour: 2 } });
await hooks.arm({ name: "standup", on: [{ kind: "armed" }], action: { prompt: "Post the standup" } });
await hooks.arm(armed.id);
const listed = await hooks.list();
const firings = await hooks.history(armed.id, { limit: 5 });
await hooks.disarm(listed[0].id);
console.log(firings, armed.next, listed[0].paused, listed[0].reason);
const deps = await graph.create("private:deps.cgraph", { preset: "software", title: "Deps" });
const ops: graph.PatchOp[] = [{ op: "upsert", id: "o_app", fields: { label: "app" } }, { op: "upsert", kind: "link", fields: { from: "o_app", to: "o_lib" } }, { op: "remove", id: "o_old" }];
const patched = await graph.patch(deps, ops, { base: deps.sha256 });
const hops = await graph.neighbors(patched, ["o_app"], { direction: "out", view: { known_at: "2026-01-01", include_proposed: true } });
const ends: string[] = hops.items.map((hop) => hop.end);
const crates = await graph.find(deps.path, { type: "Crate", where: { "p:software/version": "1.0" }, limit: 10 });
const labels = crates.items.map((item) => item.record.label);
const backing = await graph.evidence(deps, ["o_app"]);
const quoted = backing.items.map((item) => (item.from === "link" ? item.entry : item.target));
const changed = await graph.diff(patched, deps);
const more: graph.PatchOp[] = [];
more.push({ op: "remove", id: "o_gone" });
const retired = backing.items.flatMap((item) => (item.from === "claim" ? item.superseded_by : []));
console.log(ends, labels, quoted, changed.summary, patched.written[0], more, retired);
const checked = await pstack.check_plan("plans/a.md");
const saved_connections = await integrations.list();
const created = await integrations.request(saved_connections[0].id, "POST", "repos/o/r/issues", { json: { title: "t" }, query: { per_page: 5 }, headers: { accept: "application/json" }, timeout: 10 });
const detail: integrations.IssueDetail = await integrations.issue("alice on github.com", "12", { repo: "o/r" });
const open_issues = await integrations.search("alice on github.com", "", { repo: "o/r", cursor: "2" });
console.log(created.status, created.json, detail.comments_list[0]?.author?.login, open_issues.next_cursor);
await pstack.orch("--store", "dir", "unit", "add");
const issues = await github.list_issues({ owner: "o", state: "open", labels: ["bug"], "per-page": 10, filter: "mine", since: null, sort: { field: "created", extra: 1 } });
const titles: string[] = (issues.items ?? []).map((issue) => issue.title ?? "");
await github.delete({ id: 7 });
await github.zap();
await github.open({ anything: true });
await delete_.list();
await linear.whatever({ x: 1 });
const index: string = await help();
const page2 = await help("history.search");
store("titles", titles);
const kept = load<string[]>("titles");
console.log(index, page2, kept?.length, item, sessions.length, found[0].name, servers, resources, resource);
console.warn(verdict.by_name, ranked, saved.path, env, firings, checked.code);
return issues.total_count;
"#;

    static CHECKER: LazyLock<Checker> =
        LazyLock::new(|| Checker::new().expect("compile the checker"));

    fn quiet() -> Arc<dyn PhaseSink> {
        Arc::new(|_: Phase| {})
    }

    fn tool(name: &str, input_schema: Value) -> ToolView {
        ToolView {
            name: name.to_owned(),
            title: None,
            description: "Does one thing */ to a repository.".to_owned(),
            input_schema,
            output_schema: None,
            read_only: false,
        }
    }

    fn server(name: &str, state: ServerState, tools: Vec<ToolView>) -> ServerView {
        ServerView {
            name: name.to_owned(),
            title: None,
            state,
            instructions: None,
            tools,
            resources: true,
        }
    }

    fn servers() -> Vec<ServerView> {
        let list_issues = ToolView {
            output_schema: Some(json!({
                "type": "object",
                "properties": {
                    "total_count": {"type": "integer"},
                    "items": {"type": "array", "items": {"type": "object", "properties": {"title": {"type": "string"}}}},
                },
            })),
            read_only: true,
            ..tool(
                LIST_ISSUES,
                json!({
                    "type": "object",
                    "properties": {
                        "owner": {"type": "string", "description": "The repository owner."},
                        "state": {"enum": ["open", "closed"]},
                        "labels": {"type": "array", "items": {"type": "string"}},
                        "per-page": {"type": "integer"},
                        "filter": {"$ref": "#/$defs/filter"},
                        "since": {"anyOf": [{"type": "string"}, {"type": "null"}]},
                        "sort": {"type": "object", "properties": {"field": {"type": "string"}}, "required": ["field"]},
                        "remote": {"$ref": "https://example.com/schema.json"},
                    },
                    "required": ["owner"],
                    "$defs": {"filter": {"enum": ["mine", "all"]}},
                }),
            )
        };
        let delete = tool(
            "delete",
            json!({"properties": {"id": {"type": "integer"}}, "required": ["id"]}),
        );
        let open = tool(
            "open",
            json!({"properties": {"name": {"type": "string"}}, "additionalProperties": true}),
        );
        vec![
            server(
                GITHUB,
                ServerState::Connected,
                vec![
                    list_issues,
                    delete,
                    open,
                    tool("zap", json!({"type": "object"})),
                ],
            ),
            server(
                "delete",
                ServerState::Connected,
                vec![tool("list", json!({}))],
            ),
            server(LINEAR, ServerState::NeedsLogin, Vec::new()),
        ]
    }

    fn modules() -> Vec<Arc<dyn HostModule>> {
        let ctx = stub_ctx(&AgentMode::Build);
        vec![
            Arc::new(HistoryModule::new(None)),
            Arc::new(BoardModule::for_session(&ctx)),
            Arc::new(MessagingModule::for_session(&ctx)),
            Arc::new(McpModule::presenting(
                stub_session_replying(&[], None),
                servers(),
            )),
            Arc::new(DecisionsModule::new(None)),
            Arc::new(ModelsModule),
            Arc::new(EmbeddingsModule::for_session()),
            Arc::new(ToolModule::image(&ctx)),
            Arc::new(ToolModule::host(&ctx)),
            hooks::module(&ctx),
            Arc::new(ToolModule::graph(&ctx)),
            Arc::new(PstackModule),
            integrations::module(),
        ]
    }

    fn check(snippet: &str) -> Vec<Diagnostic> {
        CHECKER
            .check(&declarations(&modules()), snippet, &quiet())
            .expect("the declarations compile")
    }

    #[test]
    fn every_namespace_type_checks_as_declared() {
        assert_eq!(check(CLEAN), []);
    }

    #[test_case("await history.search(42);", ARGUMENT ; "positional_argument_of_the_wrong_type")]
    #[test_case("await history.search(\"q\", { limit: \"5\" });", ASSIGNABILITY ; "option_of_the_wrong_type")]
    #[test_case("await host.environment(1);", ARGUMENT_COUNT ; "too_many_arguments")]
    #[test_case("await github.list_issues({ owner: 1 });", ASSIGNABILITY ; "tool_argument_of_the_wrong_type")]
    #[test_case("await github.list_issues({ owner: \"o\", nope: 1 });", EXCESS_PROPERTY ; "tool_argument_the_schema_lacks")]
    #[test_case("await github.list_issues({ owner: \"o\", state: \"merged\" });", ASSIGNABILITY ; "tool_argument_outside_its_enum")]
    #[test_case("await help(1);", ARGUMENT ; "help_topic_of_the_wrong_type")]
    #[test_case("await models.structured({ input: \"x\" });", ARGUMENT ; "a_structured_call_needs_a_schema")]
    #[test_case("await board.create({ title: 42 });", ASSIGNABILITY ; "board_title_must_be_text")]
    #[test_case("await board.update('id', { title: 'fix' });", ARGUMENT ; "board_update_requires_revision")]
    #[test_case("await board.link('id', 'another_session');", ARGUMENT_COUNT ; "board_links_only_caller")]
    #[test_case("await messaging.send('@reviewer');", ARGUMENT_COUNT ; "messaging_send_needs_text")]
    #[test_case("await messaging.cancel_commission('id');", ARGUMENT_COUNT ; "messaging_cancel_needs_a_reason")]
    #[test_case("await messaging.read({ limit: '5' });", ASSIGNABILITY ; "messaging_read_limit_is_a_number")]
    #[test_case("await messaging.report_commission('id', 'note', { kind: 'done' });", ASSIGNABILITY ; "messaging_report_kind_is_one_of_the_kinds")]
    #[test_case("await messaging.retry_work('work');", ARGUMENT_COUNT ; "messaging_retry_work_needs_a_reason")]
    #[test_case("await graph.patch('a.cgraph', [{ op: 'move', id: 'o_a' }]);", ASSIGNABILITY ; "graph_patch_op_outside_the_union")]
    #[test_case("await graph.neighbors('a.cgraph', ['o_a'], { direction: 'up' });", ASSIGNABILITY ; "graph_direction_is_one_of_the_ways")]
    #[test_case("await integrations.request('c', 'FETCH', 'user');", ARGUMENT ; "integrations_method_is_an_http_method")]
    fn a_wrong_call_is_a_type_error(snippet: &str, code: u32) {
        let codes: Vec<u32> = check(snippet)
            .iter()
            .map(|diagnostic| diagnostic.code)
            .collect();
        assert_eq!(codes, [code]);
    }

    #[test]
    fn the_same_modules_give_the_same_text_whatever_their_order() {
        let mut reversed = modules();
        reversed.reverse();
        assert_eq!(declarations(&modules()), declarations(&reversed));
    }

    /// A run records the namespaces the checker was given, a server not connected among them.
    #[test]
    fn the_gateway_lists_the_namespaces_its_declarations_declare() {
        let mut declared: Vec<String> = modules()
            .iter()
            .flat_map(|module| module.declarations())
            .map(|declaration| declaration.namespace)
            .collect();
        declared.sort();
        declared.dedup();
        assert!(declared.iter().any(|namespace| namespace == LINEAR));
        let gateway = Gateway::new(stub_ctx(&AgentMode::Build), modules());
        assert_eq!(gateway.namespaces(), declared);
    }

    #[test_case(GITHUB, LIST_ISSUES, true ; "a_tool_its_server_marks_read_only")]
    #[test_case(GITHUB, "delete", false ; "an_unmarked_tool")]
    #[test_case("mcp", "search", true ; "a_catalog_read")]
    #[test_case("nowhere", "zap", false ; "an_unknown_server")]
    fn an_mcp_call_is_replay_safe_as_its_server_says(namespace: &str, name: &str, safe: bool) {
        let module = McpModule::presenting(stub_session_replying(&[], None), servers());
        assert_eq!(module.replay_safe(namespace, name), safe);
    }
}
