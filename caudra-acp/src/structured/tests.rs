use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use agent_client_protocol_schema::v1::{InitializeRequest, SessionId};
use caudra_agent::card::{CardPolicy, Tense};
use caudra_agent::code::CODE_LANGUAGE;
use caudra_agent::code::output::{CodeCall, CodeCallStatus, CodeOutput, CodeProgressEvent};
use caudra_agent::decisions::{
    DecisionFeature, DecisionNote, NoteAnchor, NoteOutcome, PendingDecision, PendingPhase,
    ScreeningVerdict,
};
use caudra_agent::notice::NoticeLogs;
use caudra_agent::tools::{CODE_TOOL_NAME, ToolEffect, ToolFailure, ToolRegistry};
use caudra_agent::types::{AutopilotEvent, ToolInput};
use caudra_agent::{
    AgentEvent, AgentInput, AgentMode, BatchProgressEvent, GuidanceOrigin, History, ImageMediaType,
    ImageSource, QueueItemId, RequestWait, StoredSession, TextOutput, ToolDoneEvent, ToolOutput,
    ToolStartEvent,
};
use caudra_config::UiConfig;
use caudra_config::config_file::project_config_path;
use caudra_config::decisions::FeatureMode;
use caudra_config::limits::{Blocked, LevelOwner, LimitPart, Refusal};
use caudra_providers::{
    Billing, ContentBlock, Message, PeerAudience, PeerMessageOrigin, PeerScreening,
    PeerScreeningKind, Role, TokenUsage,
};
use caudra_storage::StateDir;
use caudra_storage::id::MessageId;
use caudra_storage::media::{MediaHash, MediaStore};
use caudra_storage::sessions::{SESSIONS_DB_FILE, SessionDatabase};
use caudra_storage::spaces::GENERAL;
use caudra_storage::tool_ledger::ToolOutcome;
use caudra_storage::usage_ledger::LedgerPurpose;
use caudra_terminal_host::status::RequestDelay;
use rusqlite::Connection;
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;

use super::{
    CAPABILITY, INLINE_BYTES, OutputRequest, PAGE_BYTES, REFUSALS, RENDERS, RETRY_TOLD_FROM_MS,
    TAIL_LINES, bounded, bounded_output, handle, page, preview, request_delay, request_wait_later,
    stored_output,
};
use crate::asks::ClientProfile;
use crate::laid_out::LAID_OUT;
use crate::notices::NOTICE_EVENT;
use crate::outbound::{ConnectionId, Frame, Frames, Outbound};
use crate::test_support::{FIXTURE_MESSAGE_ID, Wire, transports};
use crate::{restore, translate};

const CALL: &str = "structured-call";
const MODEL: &str = "openai/gpt-5";
const PROVIDER: &str = "OpenAI";
const SLOW_AFTER_MS: u64 = 20_000;
const CWD: &str = "/project";
const BODY: &str = "hello\n";
const UNICODE: &str = "λ";
const BLESS: &str = "CAUDRA_ACP_BLESS";
const EVENT_SESSION: &str = "event-session";
const GOAL: &str = "finish the review";
const EVENT_RUN: u64 = 7;
const SHELL: &str = "shell";
const SPACE: &str = "General";
const MODULE: &str = "sheet";
const MODULE_TOOL: &str = "set";
const MODULE_CALL: &str = "sheet:set";
const DRAFTING: &str = "drafting";
const WRITING_COMMAND: &str = "Writing command";
const CALL_UPDATE: &str = "tool_call_update";
const MESSAGE_CHUNK: &str = "agent_message_chunk";
const THINKING_LEVEL: &str = "high";
const FOREIGN_META: &str = "editor";
const PEER_MESSAGE: &str = "pmsg_brisk-calm-otter";
const PEER_SENDER: &str = "reviewer";
const SCREENING_FLAG: &str = "chunk 1 of 1: 97% injection, 99% addressed to agent";
const SETTLED_MS: u64 = 12;
const SETTLED_TOKENS: u32 = 340;
const STORED_HASH: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
const EARLIER_HASH: &str = "486ea46224d1bb4fb680f34f7c9ad96a8f24ec88be73ea8e5a6c65260e9cb8a7";
const SNIPPET: &str = "6 * 7";
const CRAMMED_SNIPPET: &str = "const n = await count({ open: true }); return n";
const LAID_OUT_SNIPPET: &str = "const n = await count({ open: true });\nreturn n;";
const PROGRESS_ROW: &str = "line downloading 40%";
const LINE_START: &str = "line ";
const LONG_ROWS_PER_PAGE: usize = 8;

pub(crate) fn outputs() -> Vec<ToolOutput> {
    let samples = vec![
        json!({"Plain": {"text": BODY}}),
        json!({"Markdown": {"text": "# Result\nDone"}}),
        json!({"ReadCode": {"path": "src/main.rs", "start_line": 1, "lines": ["fn main() {}"], "total_lines": 1}}),
        json!({"ReadDir": {"text": "src/"}}),
        json!({"Diff": {"path": "src/main.rs", "before": "old\n", "after": "new\n", "summary": "1 replacement"}}),
        json!({"TodoList": [{"content": "Verify the output", "status": "in_progress", "priority": "high"}]}),
        json!({"Answers": [{"header": "Branch", "labels": ["main"]}]}),
        json!({"WriteCode": {"path": "new.rs", "byte_count": 13, "lines": ["fn main() {}"]}}),
        json!({"Patch": {"files": [{"path": "src/main.rs", "patch": "@@ -1 +1 @@\n-old\n+new\n", "additions": 1, "deletions": 1, "truncated": false}]}}),
        json!({"GrepResult": {"entries": [], "capped": {"files_scanned": 10, "files_listed": 3}}}),
        json!({"Index": {"kind": "directory", "path": CWD, "relative_path": ".", "entries": [], "total_count": 0, "truncated": false, "listing": "empty"}}),
        json!({"Memory": {"kind": "lines", "heading": "Project memory", "lines": [{"id": 1, "count": 1, "text": "Use the shared policy", "pending": false}]}}),
        json!({"Skill": {"location": "builtin:test", "body": "Read the result."}}),
        json!({"SourceCodeGraph": {"headline": "Callers", "rows": [], "footer": "No callers"}}),
        json!({"Shell": {
            "model_text": BODY, "relative_workdir": ".", "timeout_ms": 1000, "duration_ms": 12,
            "exit_code": 0, "signal": null, "timed_out": false, "output_limit_exceeded": false,
            "final_sequence": 1, "stdout_utf8_bytes": 6, "stderr_utf8_bytes": 0,
            "stdout": BODY, "stderr": "", "stdout_capture_truncated": false, "stderr_capture_truncated": false,
            "stdout_preview_truncated": false, "stderr_preview_truncated": false,
            "stdout_redraws_collapsed": 0, "stderr_redraws_collapsed": 0, "filter": null
        }}),
        json!({"Environment": {"headline": "Local host", "summary": "Linux", "facts": [{"label": "OS", "value": "Linux"}], "commands": [{"id": "git", "available": true, "version": "2"}]}}),
        json!({"Batch": {"entries": [{"tool": "file_read", "summary": "src/main.rs", "status": "Success", "effect": "read_only", "output": {"Plain": {"text": BODY}}}], "text": BODY}}),
        json!({"Instructions": {"blocks": [{"path": "AGENTS.md", "content": "Run tests."}]}}),
        json!({"SavedImage": {
            "path": "/project/image.png", "text": "Generated image",
            "media": {"sha256": STORED_HASH, "bytes": 5, "width": 2, "height": 1},
            "generated": {"model": "openai/gpt-image-1", "cost": {"kind": "estimated", "usd": 0.04}}
        }}),
        json!({"HtmlRender": {"media": {"sha256": STORED_HASH, "bytes": 5}, "title": "Preview", "bytes": 5}}),
        svg_render(),
        json!({"Sheet": {
            "action": "set", "path": "/project/budget.edited.xlsx",
            "media": {"sha256": STORED_HASH, "bytes": 5},
            "before_media": {"sha256": EARLIER_HASH, "bytes": 5},
            "step": 2,
            "follows": 1,
            "sheets": ["Q1"],
            "changed": [
                {"sheet": "Q1", "cell": "C2", "kind": "content", "input": "=B2*1.2", "value": 1440.0, "before": {"input": "=B2*1.1", "shown": "1320"}},
                {"sheet": "Q1", "cell": "C3", "kind": "content", "input": "=B3/B4", "value": null, "error": "#DIV/0!"}
            ],
            "more": 3,
            "refused": [{"sheet": "Q1", "cell": "B3", "kind": "content", "input": "310", "value": 310.0}],
            "more_refused": 1,
            "copied_from": "/project/budget.xlsx",
            "preview": {"sheet": "Q1", "range": "A1:C3", "rows": [["Item", "Cost", "With tax"], ["Rent", "1200", "1440"], ["Food", "310", ""]]},
            "text": "Changed 5 cells in budget.edited.xlsx, a copy of budget.xlsx.",
            "tells": true
        }}),
        json!({"Drawing": {
            "action": "add", "path": "/project/flow.excalidraw",
            "media": {"sha256": "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824", "bytes": 5},
            "added": ["ab", "ab-label"],
            "updated": ["a", "b"],
            "camera": {"x": 0.0, "y": 0.0, "width": 800.0, "height": 600.0},
            "text": "Changed flow.excalidraw: 2 added, 2 updated."
        }}),
        json!({"Graph": {
            "action": "patch", "path": "/project/deps.cgraph",
            "media": {"sha256": STORED_HASH, "bytes": 5},
            "before_media": {"sha256": EARLIER_HASH, "bytes": 5},
            "size": {"nodes": 2, "links": 1, "claims": 0},
            "changes": {"changed": 1, "added": 2, "removed": 0, "manifest": 0},
            "problems": ["o_app: types names t:software/Missing, which no type declares"],
            "more_problems": 2,
            "text": "{\"path\":\"deps.cgraph\",\"written\":[\"o_serde\"]}"
        }}),
        json!({"Typst": {
            "action": "compile", "path": "/project/report.typ",
            "written": ["/project/report.pdf"],
            "media": [{"sha256": STORED_HASH, "bytes": 5}],
            "pages": 3, "errors": 0, "warnings": 1,
            "text": "Compiled report.typ to report.pdf (3 pages). 1 warning."
        }}),
        json!({"Pdf": {
            "action": "diff", "path": "/project/report.pdf", "other": "/project/report-v2.pdf",
            "pages": 3, "changed_ratio": 0.25,
            "text": "Compared report.pdf with report-v2.pdf: 1 of 3 pages changed, 25.0% of their area."
        }}),
        json!({"Docs": {
            "action": "convert", "path": "/project/plan.docx", "format": "docx", "to": "pdf",
            "written": "/project/plan.pdf", "pages": 3,
            "text": "Wrote plan.pdf from plan.docx: to PDF, 3 pages."
        }}),
        json!({"Tasks": []}),
        json!({"Peers": {"kind": "sessions", "sessions": []}}),
        json!({"Mcp": {"blocks": [{"kind": "text", "text": BODY}, {"kind": "structured", "value": {"answer": 42}}]}}),
        json!({"Code": {
            "code": "const book = await sheet.set(\"budget.xlsx\", \"Q1!C2\", \"=B2*1.2\")\nconsole.log(await github.create_issue({ title: \"Budget\" }))\nawait decisions.decide(book, [])\nawait assets.fetch_logo({ name: \"logo\" })\nreturn book",
            "calls": [
                {
                    "server": "sheet", "tool": "set", "called_as": "sheet.set", "title": "set budget.xlsx",
                    "input": {"path": "budget.xlsx", "cells": {"Q1!C2": "=B2*1.2"}}, "status": "success", "duration_ms": 314,
                    "hosted": {
                        "tool": "sheet", "source": "native:caudra", "effect": "mutating",
                        "input": {"Code": {"language": "text", "code": "Q1!C2 = =B2*1.2"}},
                        "output": {"Sheet": {
                            "action": "set", "path": "/project/budget.xlsx", "media": {"sha256": STORED_HASH, "bytes": 5},
                            "before_media": {"sha256": EARLIER_HASH, "bytes": 5}, "step": 1, "sheets": ["Q1"],
                            "changed": [{"sheet": "Q1", "cell": "C2", "kind": "content", "input": "=B2*1.2", "value": 1440.0}],
                            "text": "Changed 1 cell in budget.xlsx."
                        }},
                        "annotation": "1 cell"
                    }
                },
                {
                    "server": "github", "tool": "create_issue", "called_as": "github.create_issue", "title": "Create an issue",
                    "input": {"title": "Budget"}, "status": "error",
                    "output": {"blocks": [{"kind": "text", "text": "Issues are disabled for this repository."}], "is_error": true},
                    "error": "Issues are disabled for this repository.", "failure": "other", "duration_ms": 420,
                    "interactions": [{"message": "Which repository?", "url": "https://github.example.test/authorize", "action": "accept", "by": "autopilot", "answers": [["Repository", "caudra/caudra"]]}]
                },
                {
                    "server": "decisions", "tool": "decide", "called_as": "decisions.decide", "input": {"questions": []},
                    "status": "refused", "error": "The session does not allow this call.", "failure": "denied", "helper": "decide"
                },
                {
                    "server": "assets", "tool": "fetch_logo", "called_as": "assets.fetch_logo", "input": {"name": "logo"}, "status": "success", "duration_ms": 88,
                    "output": {
                        "blocks": [
                            {"kind": "image", "mime_type": "image/png", "bytes": 5},
                            {"kind": "audio", "mime_type": "audio/wav", "bytes": 44},
                            {"kind": "resource", "uri": "file:///project/logo.svg", "mime_type": "image/svg+xml", "text": "<svg/>", "bytes": 6},
                            {"kind": "resource_link", "uri": "file:///project/brand.md", "name": "brand.md", "mime_type": "text/markdown"},
                            {"kind": "excerpt", "text": "The logo, cut here: the rest is in the output store."}
                        ],
                        "structured": {"name": "logo", "width": "wide"},
                        "kind": "executor",
                        "title": "Fetch a logo",
                        "interactions": [{"message": "Which size?", "action": "decline"}],
                        "schema_mismatch": "width: expected a number"
                    }
                }
            ],
            "stdout": "Issues are disabled for this repository.\n",
            "result": "{\"path\": \"budget.xlsx\"}",
            "outcome": {"status": "completed"},
            "state_note": "Kept book for the next run.",
            "printed_repeats": [1],
            "result_repeats": 0,
            "duration_ms": 1377,
            "unobserved": {"rejections": [{"name": "PermissionError", "message": "The user declined this call.", "code": "denied"}], "more": 2},
            "printed_truncated": true
        }}),
    ];
    let mut outputs: Vec<ToolOutput> = samples
        .into_iter()
        .map(|sample| {
            serde_json::from_value(sample.clone())
                .unwrap_or_else(|error| panic!("{sample}: {error}"))
        })
        .collect();
    outputs.push(ToolOutput::Image {
        source: ImageSource::new(ImageMediaType::Png, Arc::from("aGVsbG8=")),
        text: "Image".into(),
    });
    outputs
}

/// An inline SVG render, as the module that published it describes its picture.
fn svg_render() -> Value {
    json!({"SvgRender": {
        "media": {"sha256": STORED_HASH, "bytes": 5}, "title": "Struct layout", "bytes": 5,
        "display": "inline", "view_box": [0.0, 0.0, 320.0, 180.0]
    }})
}

pub(crate) fn variant(output: &ToolOutput) -> &'static str {
    match output {
        ToolOutput::Plain(_) => "Plain",
        ToolOutput::Markdown(_) => "Markdown",
        ToolOutput::ReadCode { .. } => "ReadCode",
        ToolOutput::ReadDir(_) => "ReadDir",
        ToolOutput::Diff { .. } => "Diff",
        ToolOutput::TodoList(_) => "TodoList",
        ToolOutput::Answers(_) => "Answers",
        ToolOutput::WriteCode { .. } => "WriteCode",
        ToolOutput::Patch { .. } => "Patch",
        ToolOutput::GrepResult { .. } => "GrepResult",
        ToolOutput::Index(_) => "Index",
        ToolOutput::Memory(_) => "Memory",
        ToolOutput::Skill(_) => "Skill",
        ToolOutput::SourceCodeGraph { .. } => "SourceCodeGraph",
        ToolOutput::Shell(_) => "Shell",
        ToolOutput::Environment { .. } => "Environment",
        ToolOutput::Batch { .. } => "Batch",
        ToolOutput::Instructions { .. } => "Instructions",
        ToolOutput::Image { .. } => "Image",
        ToolOutput::SavedImage { .. } => "SavedImage",
        ToolOutput::HtmlRender { .. } => "HtmlRender",
        ToolOutput::SvgRender { .. } => "SvgRender",
        ToolOutput::Sheet(_) => "Sheet",
        ToolOutput::Drawing(_) => "Drawing",
        ToolOutput::Graph(_) => "Graph",
        ToolOutput::Typst(_) => "Typst",
        ToolOutput::Pdf(_) => "Pdf",
        ToolOutput::Docs(_) => "Docs",
        ToolOutput::Tasks(_) => "Tasks",
        ToolOutput::Peers(_) => "Peers",
        ToolOutput::Mcp(_) => "Mcp",
        ToolOutput::Code(_) => "Code",
    }
}

fn golden(wire: Wire, name: &str, value: Value) {
    let value = wire.value(value);
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../caudra-serve/web/src/chat/fixtures/structured")
        .join(format!("{name}.json"));
    let expected = format!("{}\n", serde_json::to_string_pretty(&value).unwrap());
    if std::env::var(BLESS).as_deref() == Ok("1") {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, &expected).unwrap();
    }
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        expected,
        "{}",
        path.display()
    );
}

#[test_case((); "all_output_variants")]
fn structured_output_contract(_: ()) {
    transports(|wire| {
        let mut variants = HashSet::new();
        for output in outputs() {
            let name = variant(&output);
            assert!(variants.insert(name));
            golden(wire, name, json!({"output": output}));
        }
    });
}

/// The shapes an output takes that its variant's golden leaves out: an image kept in the media
/// store, rows of the outputs it leaves empty, fields that are absent when they say nothing, and each
/// way a code run ends other than completing.
#[test_case("image-media", json!({"Image": {"source": {"type": "media", "media_type": "image/png", "sha256": STORED_HASH, "bytes": 5, "width": 2, "height": 1}, "text": "Image"}}); "stored_image")]
#[test_case("code-running", json!({"Code": {"code": SNIPPET, "outcome": {"status": "running"}}}); "code_running")]
#[test_case("code-cancelled", json!({"Code": {"code": SNIPPET, "outcome": {"status": "cancelled"}}}); "code_cancelled")]
#[test_case("code-raised", json!({"Code": {"code": SNIPPET, "outcome": {"status": "raised", "kind": "TypeError", "message": "MCP server `github` has no tool `get_isue`.", "code": "not_found", "suggestions": ["get_issue"]}}}); "code_raised")]
#[test_case("code-rejected", json!({"Code": {"code": SNIPPET, "outcome": {"status": "rejected", "message": "Unexpected token at 1:3"}}}); "code_rejected")]
#[test_case("code-limited", json!({"Code": {"code": SNIPPET, "outcome": {"status": "limited", "message": "The run made more than 200 calls"}}}); "code_limited")]
#[test_case("code-unavailable", json!({"Code": {"code": SNIPPET, "outcome": {"status": "unavailable", "message": "No runtime can run JavaScript here"}}}); "code_unavailable")]
#[test_case("memory-hits-shared", json!({"Memory": {"kind": "hits", "query": "ssh", "hits": [{"seq": 3, "name": "ssh.md", "heading": "SSH hosts", "collection": "work"}]}}); "memory_hit_in_a_shared_collection")]
#[test_case("index-file", json!({"Index": {
    "kind": "file", "path": "/project/src/lib.rs", "relative_path": "src/lib.rs", "language": "rust",
    "skeleton": "imports: [1]\n\nfns:\n  fn run() [3-5]\n[truncated]", "source_line_count": 5, "parse_error": false, "truncated": true,
    "lines": [
        {"output_line": 1, "text": "imports: [1]", "semantic": "section", "body": null, "source_range": {"start_line": 1, "end_line": 1}},
        {"output_line": 2, "text": "", "semantic": "plain", "body": null, "source_range": null},
        {"output_line": 4, "text": "  fn run() [3-5]", "semantic": "item", "body": "fn run()", "source_range": {"start_line": 3, "end_line": 5}},
        {"output_line": 5, "text": "[truncated]", "semantic": "dimmed", "body": null, "source_range": null}
    ]
}}); "outline_of_a_file")]
#[test_case("index-directory", json!({"Index": {
    "kind": "directory", "path": "/project", "relative_path": ".", "total_count": 2, "truncated": false, "listing": "src/\nmain.rs",
    "entries": [{"name": "src", "kind": "directory"}, {"name": "main.rs", "kind": "file"}]
}}); "listing_of_a_directory")]
#[test_case("memory-note", json!({"Memory": {"kind": "notes", "notes": [{"name": "ssh.md", "tokens": 3, "origin": {"kind": "file", "path": "/state/memories/ssh.md"}, "body": BODY}]}}); "memory_note_without_tags")]
#[test_case("environment-missing", json!({"Environment": {"headline": "Local host", "summary": "Linux", "facts": [], "commands": [{"id": "bun", "available": false}]}}); "command_without_a_version")]
#[test_case("grep-matches", json!({"GrepResult": {"entries": [{"path": "src/main.rs", "groups": [{"lines": [{"line_nr": 1, "text": "fn main() {}", "is_match": true}, {"line_nr": 2, "text": "", "is_match": false}]}]}]}}); "grep_matches")]
#[test_case("source-graph-rows", json!({"SourceCodeGraph": {
    "headline": "Callers", "footer": "2 callers",
    "rows": [
        {"name": "main", "kind": "function", "path": "src/main.rs", "line_start": 1, "line_end": 3, "inbound": 0, "outbound": 1, "hops": 1, "test_scope": false, "sites": ["2"], "sites_withheld": 1, "name_only": true},
        {"name": "runs", "kind": "function", "path": "src/lib.rs", "line_start": 5, "line_end": 8, "test_scope": true}
    ]
}}); "source_graph_rows")]
#[test_case("code-timed_out", json!({"Code": {"code": SNIPPET, "outcome": {"status": "timed_out", "after_secs": 120}}}); "code_timed_out")]
fn structured_output_shape_contract(name: &str, sample: Value) {
    let output: ToolOutput = serde_json::from_value(sample).unwrap();
    transports(|wire| golden(wire, name, json!({"output": output})));
}

/// A refused call carries its refusal, whether the model made it or a snippet did.
#[test_case(
    "refused",
    SHELL,
    |refusal| refused_output(&refusal);
    "a_call"
)]
#[test_case(
    "code-refused",
    MODULE_CALL,
    |refusal| ToolOutput::Code(CodeOutput {
        code: SNIPPET.into(),
        calls: vec![CodeCall {
            server: MODULE.into(),
            tool: MODULE_TOOL.into(),
            input: json!({}),
            status: CodeCallStatus::Refused,
            error: Some(refusal.to_string()),
            failure: Some(ToolFailure::Denied),
            refusal: Some(Box::new(refusal)),
            ..CodeCall::default()
        }],
        ..CodeOutput::default()
    });
    "a_call_in_code"
)]
fn structured_refusal_contract(name: &str, tool: &str, refused: fn(Refusal) -> ToolOutput) {
    let output = refused(blocked(tool));
    transports(|wire| golden(wire, name, json!({"output": output})));
}

fn blocked(tool: &str) -> Refusal {
    Refusal::Blocked(Blocked {
        part: LimitPart::Tool,
        item: tool.into(),
        by: LevelOwner::Space {
            id: GENERAL,
            name: SPACE.into(),
        },
        reads: false,
    })
}

fn refused_output(refusal: &Refusal) -> ToolOutput {
    ToolOutput::Plain(TextOutput::refused(refusal.to_string(), refusal))
}

#[test_case((); "every_preview_field")]
fn structured_preview_contract(_: ()) {
    transports(|wire| {
        for field in [
            "preview",
            "size",
            "body",
            "roster",
            "todos",
            "patch",
            "delegations",
            "complete",
        ] {
            let event = AgentEvent::ToolInputDelta {
                id: CALL.into(),
                name: "file_write".into(),
                delta: "never exposed".into(),
                preview: (field == "preview").then(|| "new.rs".into()),
                size: (field == "size").then(|| "1 line".into()),
                body: (field == "body").then(|| BODY.into()),
                roster: (field == "roster").then(|| {
                    outputs()
                        .into_iter()
                        .find_map(|output| match output {
                            ToolOutput::Batch { entries, .. } => Some(entries),
                            _ => None,
                        })
                        .unwrap()
                }),
                todos: (field == "todos").then(|| {
                    outputs()
                        .into_iter()
                        .find_map(|output| match output {
                            ToolOutput::TodoList(items) => Some(items),
                            _ => None,
                        })
                        .unwrap()
                }),
                patch: (field == "patch").then(|| {
                    outputs()
                        .into_iter()
                        .find_map(|output| match output {
                            ToolOutput::Patch { files, .. } => Some(files),
                            _ => None,
                        })
                        .unwrap()
                }),
                delegations: if field == "delegations" {
                    vec![caudra_agent::Delegation {
                        parent_tool_use_id: CALL.into(),
                        name: Some("Review".into()),
                        prompt: Some("Read the diff.".into()),
                        task_id: None,
                    }]
                } else {
                    vec![]
                },
                complete: field == "complete",
            };
            golden(
                wire,
                &format!("preview-{field}"),
                json!({"preview": preview(&event).unwrap()}),
            );
        }
    });
}

#[test_case(json!({"wait": {"elapsed_ms": 500}}) => json!({"wait": {"elapsed_ms": 2_500}}) ; "waiting")]
#[test_case(json!({"delay_ms": 5_000}) => json!({"delay_ms": 3_000}) ; "retrying")]
#[test_case(json!({"delay_ms": 500}) => json!({"delay_ms": 0}) ; "about_to_retry")]
fn a_request_wait_told_later_moved_on(event: Value) -> Value {
    request_wait_later(json!({ "event": event }), Duration::from_secs(2))["event"].take()
}

#[test_case(request_waiting(SLOW_AFTER_MS - 1) => None ; "waiting")]
#[test_case(request_waiting(SLOW_AFTER_MS) => Some(RequestDelay::Slow { provider: PROVIDER.into() }) ; "slow")]
#[test_case(retrying(RETRY_TOLD_FROM_MS - 1) => None ; "retrying_soon")]
#[test_case(retrying(RETRY_TOLD_FROM_MS) => Some(RequestDelay::Retrying) ; "retrying")]
#[test_case(AgentEvent::RequestWait { wait: None } => None ; "output_came")]
fn a_request_is_delayed_once_its_wait_is_long(event: AgentEvent) -> Option<RequestDelay> {
    request_delay(&event)
}

fn request_waiting(elapsed_ms: u64) -> AgentEvent {
    AgentEvent::RequestWait {
        wait: Some(Box::new(RequestWait {
            provider: PROVIDER.into(),
            model: MODEL.into(),
            accepted: false,
            elapsed_ms,
            slow_after_ms: SLOW_AFTER_MS,
        })),
    }
}

fn retrying(delay_ms: u64) -> AgentEvent {
    AgentEvent::Retry {
        attempt: 1,
        message: String::new(),
        delay_ms,
    }
}

#[test_case((); "event_contract_and_connection_gate")]
fn structured_events_contract(_: ()) {
    transports(|wire| {
        let pending = PendingDecision {
            feature: DecisionFeature::ShellEffect,
            anchor: NoteAnchor::Tool(CALL.into()),
            cause: None,
            details: Vec::new(),
            phase: None,
        };
        let events = vec![
        AgentEvent::ToolOutput { id: CALL.into(), content: BODY.into() },
        AgentEvent::ToolAnnotation { id: CALL.into(), annotation: "about 2s".into() },
        AgentEvent::Decision(Box::new(DecisionNote::new(DecisionFeature::ShellEffect, FeatureMode::Enforce, NoteOutcome::Acted, "Read-only command", Vec::new(), NoteAnchor::Tool(CALL.into())))),
        AgentEvent::DecisionPending(Box::new(pending.clone())),
        AgentEvent::DecisionSettled(Box::new(pending)),
        AgentEvent::ModelUsage { usage: TokenUsage::default(), cost: Some(0.01), billing: Billing::Api, provider: "openai".into(), model: MODEL.into(), purpose: LedgerPurpose::Title, provider_account: None },
        AgentEvent::Compacting,
        AgentEvent::CompactionDone { rewrite_generation: 1 },
        AgentEvent::QueueBatchConsumed { items: Vec::new() },
        AgentEvent::QueueDrained,
        AgentEvent::BatchProgress(Box::new(BatchProgressEvent { id: CALL.into(), index: 0, entry: serde_json::from_value(json!({"tool": "file_read", "summary": "main.rs", "effect": "read_only", "status": "Running"})).unwrap() })),
        AgentEvent::CodeProgress(Box::new(CodeProgressEvent { id: CALL.into(), index: 0, call: serde_json::from_value(json!({"server": "files", "tool": "read", "input": {}, "status": "running"})).unwrap() })),
    ];
        let (plain, plain_frames) = Outbound::channel();
        let (rich, rich_frames) =
            Outbound::connection(ConnectionId::next(), usize::MAX, INLINE_BYTES * 4);
        rich.structured(true);
        let audience = plain.session();
        audience.join(&rich);
        let mut stream = super::Stream::new(Path::new(CWD));
        let session = SessionId::new("session-1");
        let registry = ToolRegistry::new();
        for event in &events {
            stream.observe(event, &registry, &audience, &session, Some(1));
        }
        assert!(plain_frames.try_iter().next().is_none());
        let fixtures: Vec<_> = rich_frames
            .queue
            .try_iter()
            .map(|frame| {
                let mut params = frame.message()["params"].clone();
                params["eventId"] = json!(CALL);
                params
            })
            .collect();
        assert_eq!(fixtures.len(), events.len());
        golden(wire, "events", json!(fixtures));
    });
}

fn noted(
    feature: DecisionFeature,
    outcome: NoteOutcome,
    screening: Option<ScreeningVerdict>,
) -> AgentEvent {
    AgentEvent::from(DecisionNote {
        screening,
        ..DecisionNote::new(
            feature,
            FeatureMode::Enforce,
            outcome,
            BODY,
            Vec::new(),
            NoteAnchor::Tool(CALL.into()),
        )
    })
}

fn waiting(
    feature: DecisionFeature,
    anchor: NoteAnchor,
    phase: Option<PendingPhase>,
) -> PendingDecision {
    PendingDecision {
        feature,
        anchor,
        cause: None,
        details: Vec::new(),
        phase,
    }
}

fn asking(feature: DecisionFeature, phase: Option<PendingPhase>) -> AgentEvent {
    AgentEvent::DecisionPending(Box::new(waiting(
        feature,
        NoteAnchor::Tool(CALL.into()),
        phase,
    )))
}

fn settled(feature: DecisionFeature, anchor: NoteAnchor) -> AgentEvent {
    AgentEvent::DecisionSettled(Box::new(waiting(feature, anchor, None)))
}

/// A decision event names its feature by the config key a title shows, and
/// says what its chip reads and how loud, beside the agent's own fields: a
/// wait that settles on a call leaves no chip, one on the turn a quiet one.
#[test_case(noted(DecisionFeature::ShellEffect, NoteOutcome::Acted, None), DecisionFeature::ShellEffect => (Some("may write".into()), Some("loud".into())) ; "a_loud_feature_that_acted")]
#[test_case(noted(DecisionFeature::SourceCodeContext, NoteOutcome::Acted, None), DecisionFeature::SourceCodeContext => (Some("reranked".into()), Some("acted".into())) ; "a_feature_that_acted")]
#[test_case(noted(DecisionFeature::MemorySearch, NoteOutcome::Shadow, None), DecisionFeature::MemorySearch => (Some("would rank".into()), Some("shadow".into())) ; "a_shadow")]
#[test_case(noted(DecisionFeature::ContentScreening, NoteOutcome::FellBack, Some(ScreeningVerdict::TimedOut)), DecisionFeature::ContentScreening => (Some("screening timed out".into()), Some("loud".into())) ; "a_screening_verdict")]
#[test_case(asking(DecisionFeature::ShellEffect, None), DecisionFeature::ShellEffect => (Some("checking writes".into()), Some("pending".into())) ; "a_wait")]
#[test_case(asking(DecisionFeature::ContentScreening, Some(PendingPhase::Queued)), DecisionFeature::ContentScreening => (Some("waiting to screen".into()), Some("pending".into())) ; "a_queued_wait")]
#[test_case(settled(DecisionFeature::ContentScreening, NoteAnchor::Tool(CALL.into())), DecisionFeature::ContentScreening => (None, None) ; "a_calls_own_wait_settling")]
#[test_case(settled(DecisionFeature::MemoryRecall, NoteAnchor::Tool(CALL.into())), DecisionFeature::MemoryRecall => (Some("no notes".into()), Some("quiet".into())) ; "a_turn_feature_settling_on_a_call")]
#[test_case(settled(DecisionFeature::ContentScreening, NoteAnchor::History(0)), DecisionFeature::ContentScreening => (Some("nothing flagged".into()), Some("quiet".into())) ; "a_turns_wait_settling")]
fn a_decision_event_says_its_chip_and_label(
    event: AgentEvent,
    feature: DecisionFeature,
) -> (Option<String>, Option<String>) {
    let mut sent = super::event(&event).unwrap();
    let fields = sent.as_object_mut().unwrap();
    let label = fields.remove(super::DECISION_LABEL);
    let chip = fields.remove(super::DECISION_CHIP);
    let tone = fields.remove(super::DECISION_TONE);

    assert_eq!(label, Some(json!(feature.label())));
    assert_eq!(sent, serde_json::to_value(&event).unwrap());
    let text = |value: Option<Value>| value.map(|value| value.as_str().unwrap().to_owned());
    (text(chip), text(tone))
}

#[test_case(false ; "hidden")]
#[test_case(true ; "shown")]
fn a_sessions_ui_config_reads_its_projects_show_decisions(shown: bool) {
    let project = TempDir::new().unwrap();
    let config = project_config_path(project.path());
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, format!("[ui]\nshow_decisions = {shown}\n")).unwrap();

    assert_eq!(super::ui_config(project.path()).show_decisions, shown);
}

pub(crate) fn runtime_events() -> Vec<(AgentEvent, Value)> {
    vec![
        (
            AgentEvent::ToolPending {
                id: CALL.into(),
                name: "file_read".into(),
            },
            json!({"type": "tool_pending", "id": CALL, "name": "file_read"}),
        ),
        (
            AgentEvent::Autopilot(AutopilotEvent::Engaged {
                engagement: 1,
                goal: Some(GOAL.into()),
            }),
            json!({"type": "autopilot", "event": "engaged", "engagement": 1, "goal": GOAL}),
        ),
        (
            AgentEvent::GoalEvaluating { evaluation: 2 },
            json!({"type": "goal_evaluating", "evaluation": 2}),
        ),
        (
            AgentEvent::GoalDeferred {
                active_background_tasks: 1,
            },
            json!({"type": "goal_deferred", "active_background_tasks": 1}),
        ),
        (
            AgentEvent::GoalWaiting {
                evaluations: 2,
                attempt: 1,
                limit: 3,
                delay_ms: 1000,
            },
            json!({"type": "goal_waiting", "evaluations": 2, "attempt": 1,
                "limit": 3, "delay_ms": 1000}),
        ),
        (
            AgentEvent::SettingsChanged {
                model: MODEL.into(),
                thinking: None,
            },
            json!({"type": "settings_changed", "model": MODEL}),
        ),
        (AgentEvent::MemoryChanged, json!({"type": "memory_changed"})),
        (
            AgentEvent::Injected {
                text: BODY.into(),
                message_id: None,
                task_event: None,
                peer_event: None,
                hook_event: None,
                autopilot_event: None,
            },
            json!({"type": "injected", "text": BODY}),
        ),
        (
            AgentEvent::Injected {
                text: BODY.into(),
                message_id: Some(FIXTURE_MESSAGE_ID.parse().unwrap()),
                task_event: None,
                peer_event: None,
                hook_event: None,
                autopilot_event: None,
            },
            json!({"type": "injected", "text": BODY, "message_id": FIXTURE_MESSAGE_ID}),
        ),
        (
            AgentEvent::Injected {
                text: BODY.into(),
                message_id: None,
                task_event: None,
                peer_event: Some(screened_peer()),
                hook_event: None,
                autopilot_event: None,
            },
            json!({"type": "injected", "text": BODY, "peer_event": {
                "message_id": PEER_MESSAGE, "sender_name": PEER_SENDER,
                "reply_target": PEER_SENDER, "reply_to": null,
                "screening": {"kind": "flagged", "details": [SCREENING_FLAG]}}}),
        ),
        (
            AgentEvent::PromptProgress {
                processed: 1,
                total: 2,
                cache: 0,
            },
            json!({"type": "prompt_progress", "processed": 1, "total": 2, "cache": 0}),
        ),
        (
            AgentEvent::RequestWait {
                wait: Some(Box::new(RequestWait {
                    provider: "Anthropic".into(),
                    model: MODEL.into(),
                    accepted: true,
                    elapsed_ms: 1,
                    slow_after_ms: 2,
                })),
            },
            json!({"type": "request_wait", "wait": {"provider": "Anthropic", "model": MODEL,
                "accepted": true, "elapsed_ms": 1, "slow_after_ms": 2}}),
        ),
        (
            AgentEvent::RequestWait { wait: None },
            json!({"type": "request_wait", "wait": null}),
        ),
        (AgentEvent::AuthRestored, json!({"type": "auth_restored"})),
    ]
}

/// A peer message the model read with the caution screening adds, as a
/// client's owner sees its flags.
fn screened_peer() -> PeerMessageOrigin {
    PeerMessageOrigin {
        message_id: PEER_MESSAGE.into(),
        audience: PeerAudience::Direct,
        sender_name: PEER_SENDER.into(),
        sender_handle: None,
        reply_target: PEER_SENDER.into(),
        reply_to: None,
        external: false,
        ingress: false,
        automation: None,
        assignment: None,
        sender_machine: None,
        delivery: None,
        thread: None,
        topic_thread: None,
        commission: None,
        screening: Some(Box::new(PeerScreening {
            kind: PeerScreeningKind::Flagged,
            details: vec![SCREENING_FLAG.into()],
        })),
    }
}

#[test_case((); "runtime_events_reach_each_opted_in_connection")]
fn runtime_events_contract(_: ()) {
    transports(|wire| {
        let (plain, plain_frames) = Outbound::channel();
        let (first, first_frames) =
            Outbound::connection(ConnectionId::next(), usize::MAX, usize::MAX);
        let (second, second_frames) =
            Outbound::connection(ConnectionId::next(), usize::MAX, usize::MAX);
        first.structured(true);
        second.structured(true);
        let audience = plain.session();
        audience.join(&first);
        audience.join(&second);
        let session = SessionId::new(EVENT_SESSION);
        let mut stream = super::Stream::new(Path::new(CWD));
        let registry = ToolRegistry::new();
        let raw = |frames: &Frames| {
            frames
                .queue
                .try_iter()
                .map(|frame| wire.value(frame.message()))
                .filter(|frame| frame["params"]["event"]["type"] != NOTICE_EVENT)
                .collect::<Vec<_>>()
        };
        for (event, expected) in runtime_events() {
            stream.observe(&event, &registry, &audience, &session, Some(EVENT_RUN));
            let [first] = raw(&first_frames).try_into().unwrap();
            let [second] = raw(&second_frames).try_into().unwrap();
            assert_eq!(first, second);
            assert_eq!(first["method"], super::EVENT_METHOD);
            assert_eq!(first["params"]["sessionId"], session.0.as_ref());
            assert_eq!(first["params"]["runId"], EVENT_RUN);
            assert_eq!(first["params"]["event"], expected);
        }
        assert!(plain_frames.is_empty());
        assert!(first_frames.queue.is_empty());
        assert!(second_frames.queue.is_empty());
    });
}

#[test_case((); "injected_text_uses_bounded_output_pages")]
fn oversized_runtime_event_is_readable(_: ()) {
    transports(|wire| {
        let message = UNICODE.repeat(INLINE_BYTES);
        let event = AgentEvent::Injected {
            text: message.clone(),
            message_id: None,
            task_event: None,
            peer_event: None,
            hook_event: None,
            autopilot_event: None,
        };
        let (outbound, frames) = Outbound::channel();
        outbound.structured(true);
        let session = SessionId::new(EVENT_SESSION);
        let mut stream = super::Stream::new(Path::new(CWD));
        stream.observe(&event, &ToolRegistry::new(), &outbound, &session, None);
        let frame = wire.value(frames.try_recv().unwrap().message());
        let params = &frame["params"];
        assert_eq!(params["event"]["deferred"], true);
        let request = OutputRequest {
            session_id: session,
            tool_call_id: params["eventId"].as_str().unwrap().into(),
            handle: params["event"]["handle"].as_str().unwrap().into(),
            offset: 0,
            limit: PAGE_BYTES,
        };
        let stored = outbound.output(&request).unwrap();
        let value: Value = serde_json::from_str(&stored).unwrap();
        assert_eq!(value["type"], "injected");
        assert_eq!(value["text"], message);
        assert!(page(&stored, &request).unwrap().next_offset.is_some());
    });
}

#[test_case("file_read", ToolEffect::ReadOnly, false; "read")]
#[test_case("file_write", ToolEffect::Mutating, false; "write")]
#[test_case("shell", ToolEffect::Mutating, true; "shell")]
#[test_case("code", ToolEffect::Isolated, true; "code")]
#[test_case("task", ToolEffect::Mutating, true; "task")]
#[test_case("memory", ToolEffect::ReadOnly, false; "memory_read")]
#[test_case("view_image", ToolEffect::ReadOnly, false; "image")]
#[test_case("structured_output", ToolEffect::ReadOnly, true; "returned_result")]
fn structured_card_contract(tool: &str, effect: ToolEffect, drafting: bool) {
    transports(|wire| {
        let policy = CardPolicy::from(&UiConfig::default());
        golden(
            wire,
            &format!("card-{tool}"),
            json!({"card": policy.hints(tool, effect, "README.md", Tense::Present, drafting)}),
        );
    });
}

/// What a structured client reads of a finished call: how long it ran and
/// the token estimate its card quotes, beside the name every client reads.
#[test]
fn structured_settlement_contract() {
    transports(|wire| {
        let mut done = ToolDoneEvent::error(CALL.into(), String::new());
        done.is_error = false;
        done.tool = Arc::from(SHELL);
        done.accounting.source = Some(Arc::from(SHELL));
        done.accounting.outcome = Some(ToolOutcome::Ok);
        done.accounting.duration_ms = SETTLED_MS;
        done.accounting.result_tokens = Some(SETTLED_TOKENS);
        let update =
            serde_json::to_value(translate::tool_done(&done, Path::new(CWD), None)).unwrap();
        golden(wire, "settled", json!({"_meta": update["_meta"]}));
    });
}

#[test_case(json!(1), true; "opts_in")]
#[test_case(json!(true), false; "bool_is_not_version")]
#[test_case(json!(2), false; "unknown_version")]
#[test_case(Value::Null, false; "default_is_plain")]
fn capability_is_versioned(value: Value, enabled: bool) {
    transports(|wire| {
        let request: InitializeRequest = serde_json::from_value(wire.value(
            json!({"protocolVersion": 1, "clientCapabilities": {"_meta": {CAPABILITY: value}}}),
        ))
        .unwrap();
        assert_eq!(ClientProfile::from_initialize(&request).structured, enabled);
    });
}

#[test_case((); "deferred_utf8_pages")]
fn oversized_output_is_reassembled_without_loss(_: ()) {
    transports(|wire| {
        let output = ToolOutput::Plain(UNICODE.repeat(INLINE_BYTES).into());
        let (stub, text) = bounded(&output).unwrap();
        let text = text.unwrap();
        golden(wire, "deferred", json!({"output": stub}));
        let mut request = OutputRequest {
            session_id: SessionId::new("s"),
            tool_call_id: CALL.into(),
            handle: handle(&text),
            offset: 0,
            limit: PAGE_BYTES - 1,
        };
        let mut restored = String::new();
        loop {
            let part = wire.value(serde_json::to_value(page(&text, &request).unwrap()).unwrap());
            let text = part["text"].as_str().unwrap();
            assert!(text.len() <= request.limit);
            restored.push_str(text);
            match part["nextOffset"].as_u64().map(|offset| offset as usize) {
                Some(next) => request.offset = next,
                None => break,
            }
        }
        assert_eq!(
            serde_json::from_str::<Value>(&restored).unwrap(),
            serde_json::to_value(output).unwrap()
        );
    });
}

/// A render a `code` run published inside a batch, which a client shows before it reads the
/// pages of the run's output.
#[test_case((); "nested_renders")]
fn deferred_output_lists_the_renders_it_holds(_: ()) {
    let html = json!({"HtmlRender": {"media": {"sha256": EARLIER_HASH, "bytes": 5}, "title": "Preview", "bytes": 5}});
    let hosted =
        |output: &Value| json!({"tool": "html_render", "effect": "isolated", "output": output});
    let output: ToolOutput = serde_json::from_value(json!({"Batch": {"text": BODY, "entries": [
        {"tool": "shell", "summary": BODY, "status": "Success", "effect": "read_only", "output": {"Plain": {"text": UNICODE.repeat(INLINE_BYTES)}}},
        {"tool": "code", "summary": SNIPPET, "status": "Success", "effect": "isolated", "output": {"Code": {"code": SNIPPET, "outcome": {"status": "completed"}, "calls": [
            {"server": "render", "tool": "svg", "input": {}, "status": "success", "hosted": hosted(&svg_render())},
            {"server": "render", "tool": "help", "input": {}, "status": "success"},
            {"server": "render", "tool": "html", "input": {}, "status": "success", "hosted": hosted(&html)}
        ]}}}
    ]}}))
    .unwrap();

    let (stub, text) = bounded_output(&output).unwrap();

    assert!(text.is_some());
    assert_eq!(
        stub[RENDERS],
        json!([{"path": [1, 0], "output": svg_render()}, {"path": [1, 2], "output": html}])
    );
}

/// The refused calls of a batch and of a `code` run inside it, which a client offers to lift before
/// it reads the pages. The last call shares its refusal with the tool behind it.
#[test_case((); "nested_refusals")]
fn deferred_output_lists_the_refusals_it_holds(_: ()) {
    let (shell, module) = (blocked(SHELL), blocked(MODULE_CALL));
    let output: ToolOutput = serde_json::from_value(json!({"Batch": {"text": BODY, "entries": [
        {"tool": SHELL, "summary": BODY, "status": "Success", "effect": "read_only", "output": {"Plain": {"text": UNICODE.repeat(INLINE_BYTES)}}},
        {"tool": SHELL, "summary": BODY, "status": "Error", "effect": "mutating", "output": refused_output(&shell)},
        {"tool": "code", "summary": SNIPPET, "status": "Success", "effect": "isolated", "output": {"Code": {"code": SNIPPET, "outcome": {"status": "completed"}, "calls": [
            {"server": MODULE, "tool": "help", "input": {}, "status": "success"},
            {"server": MODULE, "tool": MODULE_TOOL, "input": {}, "status": "refused", "refusal": module},
            {"server": MODULE, "tool": MODULE_TOOL, "input": {}, "status": "error", "refusal": module, "hosted": {"tool": MODULE, "effect": "mutating", "output": refused_output(&module)}}
        ]}}}
    ]}}))
    .unwrap();

    let (stub, _) = bounded_output(&output).unwrap();

    assert_eq!(
        stub[REFUSALS],
        json!([{"path": [1], "refusal": shell}, {"path": [2, 1], "refusal": module}, {"path": [2, 2], "refusal": module}])
    );
    transports(|wire| golden(wire, "deferred-refused", json!({"output": stub})));
}

#[test_case((); "its_own_refusal")]
fn deferred_output_lists_what_refused_it(_: ()) {
    let refusal = blocked(SHELL);
    let long = TextOutput::refused(UNICODE.repeat(INLINE_BYTES), &refusal);
    let (stub, _) = bounded_output(&ToolOutput::Plain(long)).unwrap();
    assert_eq!(stub[REFUSALS], json!([{"path": [], "refusal": refusal}]));
}

#[test_case((); "small_output")]
fn inline_output_lists_no_renders(_: ()) {
    let (inline, text) = bounded_output(&serde_json::from_value(svg_render()).unwrap()).unwrap();
    assert!(text.is_none());
    assert_eq!(inline, svg_render());
}

#[test_case(0, 0; "zero_limit")]
#[test_case(0, PAGE_BYTES + 1; "large_limit")]
#[test_case(1, 4; "mid_character")]
#[test_case(100, 4; "past_end")]
fn invalid_pages_are_refused(offset: usize, limit: usize) {
    transports(|wire| {
        let request = serde_json::from_value(wire.value(json!({
        "sessionId": "s", "toolCallId": CALL, "handle": handle(UNICODE), "offset": offset, "limit": limit,
    }))).unwrap();
        assert!(page(UNICODE, &request).is_err());
    });
}

#[test_case(false; "live")]
#[test_case(true; "replay")]
fn shared_sessions_project_for_each_connection(replay: bool) {
    transports(|wire| {
        let (plain, plain_frames) =
            Outbound::connection(ConnectionId::next(), usize::MAX, INLINE_BYTES * 4);
        let (rich, rich_frames) =
            Outbound::connection(ConnectionId::next(), usize::MAX, INLINE_BYTES * 4);
        rich.structured(true);
        let sid = SessionId::new("shared-session");
        let registry = ToolRegistry::new();
        let original = translate::tool_preview(&registry, CALL, "shell", BODY.into(), true);
        let mut update = original.clone();
        let output = ToolOutput::Plain("x".repeat(INLINE_BYTES / 2).into());
        super::extend(&mut update, json!({"output": output}));
        let session = plain.session();
        if replay {
            session
                .attach_snapshot(&plain, &sid, vec![update.clone()], None)
                .unwrap();
            session
                .attach_snapshot(&rich, &sid, vec![update], None)
                .unwrap();
        } else {
            session.join(&rich);
            session.session_update(&sid, update);
        }
        let plain = plain_frames
            .queue
            .try_iter()
            .map(|frame| wire.value(frame.message()))
            .find_map(|frame| frame["params"].get("update").cloned())
            .unwrap();
        let rich = rich_frames
            .queue
            .try_iter()
            .map(|frame| wire.value(frame.message()))
            .find_map(|frame| frame["params"].get("update").cloned())
            .unwrap();
        assert_eq!(plain, serde_json::to_value(original).unwrap());
        assert_eq!(
            rich["_meta"]["caudra"]["output"],
            serde_json::to_value(output).unwrap()
        );
    });
}

#[test_case("Patch"; "patch")]
#[test_case("Shell"; "shell")]
#[test_case("ReadCode"; "read_code")]
#[test_case("TodoList"; "todos")]
#[test_case("Diff"; "diff")]
#[test_case("HtmlRender"; "html_render")]
#[test_case("SvgRender"; "svg_render")]
fn saved_output_replays_with_the_same_structured_body(kind: &str) {
    transports(|wire| {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().into());
        let output = outputs()
            .into_iter()
            .find(|output| variant(output) == kind)
            .unwrap();
        let expected = serde_json::to_value(&output).unwrap();
        let mut session = StoredSession::new(MODEL, CWD);
        session.insert_tool_output(CALL.into(), output);
        session.save(&storage).unwrap();
        let request = OutputRequest {
            session_id: SessionId::new(session.id.to_string()),
            tool_call_id: CALL.into(),
            handle: String::new(),
            offset: 0,
            limit: PAGE_BYTES,
        };
        assert_eq!(
            serde_json::from_str::<Value>(&stored_output(&storage, &request).unwrap()).unwrap(),
            expected
        );
        let history = History::new(vec![
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::ToolUse {
                    id: CALL.into(),
                    name: "file_read".into(),
                    input: json!({"path": "src/main.rs"}),
                    thought_signature: None,
                }],
                ..Default::default()
            },
            Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: CALL.into(),
                    content: BODY.into(),
                    is_error: false,
                    output_ref: None,
                }],
                ..Default::default()
            },
        ]);
        let registry = ToolRegistry::new();
        let updates = restore::replay(
            &registry,
            &history,
            Path::new(CWD),
            &storage,
            &restore::Kept {
                outputs: session.tool_outputs(),
                records: session.tool_records(),
                turn_totals: session.turn_totals(),
                decisions: &[],
                notices: &NoticeLogs::default(),
                spans: &[],
                archived: 0,
            },
            crate::translate::Media::Inline,
        );
        let (outbound, frames) = Outbound::channel();
        outbound.structured(true);
        for update in updates {
            outbound.session_update(&request.session_id, update);
        }
        let frames: Vec<_> = frames
            .try_iter()
            .map(|frame| wire.value(frame.message()))
            .collect();
        assert!(
        frames
            .iter()
            .any(|frame| frame.pointer("/params/update/_meta/caudra/output") == Some(&expected))
    );
        let plain = translate::replay_history(&registry, &history, Path::new(CWD), None, None);
        assert!(plain.iter().all(|update| {
            serde_json::to_value(update)
                .unwrap()
                .pointer("/_meta/caudra/output")
                .is_none()
        }));
    });
}

/// A page of a stored output reads that output's row alone, so a session
/// whose history no longer loads still pages it.
#[test]
fn a_stored_output_pages_without_loading_its_session() {
    transports(|wire| {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().into());
        let output: ToolOutput =
            serde_json::from_value(json!({"Plain": {"text": BODY.repeat(INLINE_BYTES)}})).unwrap();
        let (deferred, Some(text)) = bounded(&output).unwrap() else {
            panic!("the output is inline");
        };
        let mut session = StoredSession::new(MODEL, CWD);
        session.replace_messages(History::new(vec![Message::user(BODY.into())]).into_items());
        session.insert_tool_output(CALL.into(), output);
        session.save(&storage).unwrap();
        Connection::open(temp.path().join(SESSIONS_DB_FILE))
            .unwrap()
            .execute("UPDATE main_history_items SET payload = X'00'", [])
            .unwrap();
        let request = OutputRequest {
            session_id: SessionId::new(session.id.to_string()),
            tool_call_id: CALL.into(),
            handle: deferred["handle"].as_str().unwrap().to_owned(),
            offset: 0,
            limit: PAGE_BYTES,
        };

        let stored = stored_output(&storage, &request).unwrap();

        let loaded: Result<StoredSession, _> =
            SessionDatabase::open_read_only(&storage).and_then(|db| db.load(session.id));
        assert!(loaded.is_err(), "the damaged history still loads");
        assert_eq!(
            wire.value(serde_json::to_value(page(&stored, &request).unwrap()).unwrap())["text"],
            text[..PAGE_BYTES]
        );
    });
}

#[test_case(false; "live")]
#[test_case(true; "replay")]
fn prompt_media_stays_inline_only_for_plain_clients(replay: bool) {
    transports(|wire| {
        let temp = TempDir::new().unwrap();
        let store = MediaStore::new(&StateDir::from_path(temp.path().into()));
        let input = AgentInput {
            paste_ranges: Vec::new(),
            message: String::new(),
            message_id: None,
            mode: AgentMode::Build,
            plan: None,
            images: vec![ImageSource::new(ImageMediaType::Png, Arc::from("aGVsbG8="))],
            documents: Vec::new(),
            mentions: Vec::new(),
            commits: Vec::new(),
            preamble: Vec::new(),
            thinking: Default::default(),
            fast: false,
            prompt: None,
            resume: false,
        };
        let updates =
            translate::prompt_echo(MessageId::generate(), &input.message, &input.images, &store);
        let (plain, plain_frames) =
            Outbound::connection(ConnectionId::next(), usize::MAX, INLINE_BYTES);
        let (rich, rich_frames) =
            Outbound::connection(ConnectionId::next(), usize::MAX, INLINE_BYTES);
        rich.structured(true);
        let sid = SessionId::new("media-session");
        let session = plain.session();
        if replay {
            session
                .attach_snapshot(&plain, &sid, updates.clone(), None)
                .unwrap();
            session.attach_snapshot(&rich, &sid, updates, None).unwrap();
        } else {
            session.join(&rich);
            for update in updates {
                session.session_update(&sid, update);
            }
        }
        let image = |frame: Frame| {
            wire.value(frame.message())
                .pointer("/params/update/content")
                .cloned()
        };
        let plain = plain_frames.queue.try_iter().find_map(image).unwrap();
        let rich = rich_frames.queue.try_iter().find_map(image).unwrap();
        assert_eq!(plain["data"], "aGVsbG8=");
        assert_eq!(rich["data"], "");
        assert_eq!(
            rich["_meta"]["caudra"]["media"]["sha256"],
            MediaHash::of(b"hello").as_str()
        );
    });
}

const GUIDED_TASK: &str = "guided-task";
const GUIDANCE_TEXT: &str = "use the staging database";

/// The strict web parser takes the guidance frame's keys as they are, so
/// whoever sent the guidance stays in process.
#[test_case(GuidanceOrigin::User; "user")]
#[test_case(GuidanceOrigin::Agent; "agent")]
fn a_guidance_frame_carries_no_origin(origin: GuidanceOrigin) {
    let id = QueueItemId::new();
    let frame = super::event(&AgentEvent::TaskGuidanceQueued {
        task_id: GUIDED_TASK.into(),
        id,
        text: GUIDANCE_TEXT.into(),
        interrupt: false,
        superseded: None,
        origin,
    })
    .unwrap();

    assert_eq!(
        frame,
        json!({
            "type": "task_guidance_queued",
            "task_id": GUIDED_TASK,
            "id": id,
            "text": GUIDANCE_TEXT,
            "interrupt": false,
            "superseded": null,
        })
    );
}

fn pending() -> AgentEvent {
    AgentEvent::ToolPending {
        id: CALL.into(),
        name: SHELL.into(),
    }
}

fn fragment(complete: bool) -> AgentEvent {
    AgentEvent::ToolInputDelta {
        id: CALL.into(),
        name: SHELL.into(),
        delta: String::new(),
        preview: None,
        size: None,
        body: None,
        roster: None,
        todos: None,
        patch: None,
        delegations: Vec::new(),
        complete,
    }
}

fn start() -> AgentEvent {
    AgentEvent::ToolStart(Box::new(ToolStartEvent {
        id: CALL.into(),
        effect: ToolEffect::Mutating,
        tool: Arc::from(SHELL),
        summary: String::new(),
        render_header: None,
        annotation: None,
        input: None,
        raw_input: None,
        output: None,
        early: false,
    }))
}

fn done() -> AgentEvent {
    let mut done = ToolDoneEvent::error(CALL.into(), String::new());
    done.tool = Arc::from(SHELL);
    AgentEvent::ToolDone(Box::new(done))
}

/// The fields the last of `events` adds to its call's update.
fn observed(events: &[AgentEvent]) -> Value {
    let (outbound, _frames) = Outbound::channel();
    let mut stream = super::Stream::new(Path::new(CWD));
    let session = SessionId::new(CALL);
    let registry = ToolRegistry::new();
    events
        .iter()
        .map(|event| stream.observe(event, &registry, &outbound, &session, None))
        .last()
        .unwrap()
}

#[test_case(vec![pending()], Some(json!(DRAFTING)); "announced")]
#[test_case(vec![pending(), fragment(false)], Some(json!(DRAFTING)); "still_written")]
#[test_case(vec![pending(), fragment(true)], Some(Value::Null); "written_in_full")]
#[test_case(vec![pending(), start()], Some(Value::Null); "started")]
#[test_case(vec![start(), fragment(false)], None; "a_started_call_waits_on_nothing_new")]
#[test_case(vec![start(), fragment(true)], None; "a_started_call_stays_started")]
#[test_case(vec![start(), done()], Some(Value::Null); "finished")]
fn a_call_says_what_it_waits_on(events: Vec<AgentEvent>, stage: Option<Value>) {
    assert_eq!(observed(&events).get(super::STAGE), stage.as_ref());
}

fn crammed_output() -> ToolOutput {
    serde_json::from_value(
        json!({ "Code": { "code": CRAMMED_SNIPPET, "outcome": { "status": "completed" } } }),
    )
    .unwrap()
}

fn snippet_start() -> AgentEvent {
    let AgentEvent::ToolStart(mut started) = start() else {
        unreachable!()
    };
    started.input = Some(ToolInput::Code {
        language: CODE_LANGUAGE.into(),
        code: CRAMMED_SNIPPET.into(),
    });
    AgentEvent::ToolStart(started)
}

fn snippet_done() -> AgentEvent {
    let mut done = ToolDoneEvent::error(CALL.into(), String::new());
    done.output = crammed_output();
    AgentEvent::ToolDone(Box::new(done))
}

#[test_case(vec![snippet_start()], true; "started")]
#[test_case(vec![snippet_start(), fragment(true)], false; "written")]
#[test_case(vec![snippet_start(), snippet_done()], true; "finished")]
fn a_snippet_is_sent_laid_out_once_it_runs(events: Vec<AgentEvent>, sent: bool) {
    let shown = sent.then(|| json!({ CRAMMED_SNIPPET: LAID_OUT_SNIPPET }));
    assert_eq!(observed(&events).get(LAID_OUT), shown.as_ref());
}

#[test]
fn a_replayed_snippet_is_sent_laid_out() {
    let temp = TempDir::new().unwrap();
    let storage = StateDir::from_path(temp.path().into());
    let mut session = StoredSession::new(MODEL, CWD);
    session.insert_tool_output(CALL.into(), crammed_output());
    let history = History::new(vec![
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: CALL.into(),
                name: CODE_TOOL_NAME.into(),
                input: json!({ "code": CRAMMED_SNIPPET }),
                thought_signature: None,
            }],
            ..Default::default()
        },
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: CALL.into(),
                content: BODY.into(),
                is_error: false,
                output_ref: None,
            }],
            ..Default::default()
        },
    ]);
    let updates = restore::replay(
        &ToolRegistry::new(),
        &history,
        Path::new(CWD),
        &storage,
        &restore::Kept {
            outputs: session.tool_outputs(),
            records: session.tool_records(),
            turn_totals: session.turn_totals(),
            decisions: &[],
            notices: &NoticeLogs::default(),
            spans: &[],
            archived: 0,
        },
        translate::Media::Inline,
    );
    let shown = json!({ CRAMMED_SNIPPET: LAID_OUT_SNIPPET });
    assert!(updates.iter().any(|update| {
        serde_json::to_value(update)
            .unwrap()
            .pointer(&format!("/_meta/caudra/{LAID_OUT}"))
            == Some(&shown)
    }));
}

#[test_case(vec![pending()], WRITING_COMMAND; "announced")]
#[test_case(vec![pending(), fragment(false)], WRITING_COMMAND; "still_written")]
#[test_case(vec![pending(), fragment(true)], "Run"; "written_in_full")]
#[test_case(vec![pending(), start()], "Running"; "started")]
fn a_call_is_carded_from_its_announcement(events: Vec<AgentEvent>, label: &str) {
    let card = &observed(&events)["card"];

    assert_eq!(card["label"], label);
    assert_eq!(card["family"], SHELL);
    assert_eq!(card["window"], true);
}

/// A batch child's row reaches a structured client as its batch reported it,
/// both as the row moves and on the batch's output, and says nothing of an
/// early run when the batch started the child itself.
#[test_case(json!({}) ; "a_child_its_batch_started")]
#[test_case(json!({"provenance": "early"}) ; "a_child_started_early")]
#[test_case(json!({"provenance": "adopted"}) ; "a_child_its_batch_adopted")]
#[test_case(json!({"provenance": "adopted", "revised": true}) ; "a_child_adopted_with_revised_arguments")]
#[test_case(json!({"provenance": "abandoned"}) ; "a_child_no_batch_claimed")]
fn a_batch_childs_row_says_where_its_early_run_ended_up(lifecycle: Value) {
    let mut row = json!({"tool": "file_read", "effect": "read_only", "summary": "main.rs", "status": "Success"});
    row.as_object_mut()
        .unwrap()
        .extend(lifecycle.as_object().unwrap().clone());
    let moved = AgentEvent::BatchProgress(Box::new(BatchProgressEvent {
        id: CALL.into(),
        index: 0,
        entry: serde_json::from_value(row.clone()).unwrap(),
    }));
    let output: ToolOutput =
        serde_json::from_value(json!({"Batch": {"entries": [&row], "text": ""}})).unwrap();

    assert_eq!(super::event(&moved).unwrap()["entry"], row);
    assert_eq!(
        serde_json::to_value(&output).unwrap()["Batch"]["entries"][0],
        row
    );
}

fn update_line(kind: &str, meta: Option<Value>) -> String {
    let mut update = json!({"sessionUpdate": kind, "toolCallId": CALL});
    if let Some(meta) = meta {
        update["_meta"] = meta;
    }
    json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": CALL, "update": update}})
        .to_string()
}

#[test_case(
    CALL_UPDATE,
    json!({"caudra": {"toolName": SHELL, "stage": null, "outcome": "cancelled", "durationMs": 4, "card": {}}}),
    Some(json!({"caudra": {"toolName": SHELL}}));
    "a_call_keeps_its_name"
)]
#[test_case(
    CALL_UPDATE,
    json!({"caudra": {"toolName": SHELL, "annotation": "2 files · ~340 tokens", "resultTokens": SETTLED_TOKENS}}),
    Some(json!({"caudra": {"toolName": SHELL}}));
    "a_finished_call_keeps_its_estimate_from_a_plain_client"
)]
#[test_case(
    CALL_UPDATE,
    json!({"caudra": {"toolName": SHELL, "plainOnly": true}}),
    Some(json!({"caudra": {"toolName": SHELL}}));
    "the_plain_marker_goes"
)]
#[test_case(
    CALL_UPDATE,
    json!({"caudra": {"toolName": SHELL, "provenance": "early"}}),
    Some(json!({"caudra": {"toolName": SHELL}}));
    "an_early_start_reads_as_any_start"
)]
#[test_case(
    CALL_UPDATE,
    json!({"caudra": {"toolName": SHELL, "provenance": "abandoned", "abandoned": {"reason": "not_claimed", "finished": true}, "revised": true}}),
    Some(json!({"caudra": {"toolName": SHELL}}));
    "a_replayed_call_says_nothing_of_its_early_run"
)]
#[test_case(
    MESSAGE_CHUNK,
    json!({"caudra": {"model": MODEL, "thinking": THINKING_LEVEL}}),
    None;
    "a_stamped_chunk_has_no_meta"
)]
#[test_case(
    MESSAGE_CHUNK,
    json!({"caudra": {"model": MODEL, "thinking": null}, FOREIGN_META: 1}),
    Some(json!({FOREIGN_META: 1}));
    "a_stamped_chunk_keeps_what_others_put"
)]
#[test_case(
    MESSAGE_CHUNK,
    json!({"caudra": {"model": MODEL, "media": {"sha256": CALL}}}),
    Some(json!({"caudra": {"media": {"sha256": CALL}}}));
    "a_stamped_chunk_keeps_its_other_fields"
)]
fn a_plain_client_reads_a_line_without_structured_fields(
    kind: &str,
    meta: Value,
    left: Option<Value>,
) {
    let super::Legacy::Stripped(line) = super::legacy(&update_line(kind, Some(meta))) else {
        panic!("the line was not stripped");
    };

    assert_eq!(*line, update_line(kind, left));
}

#[test_case(json!({"caudra": {"toolName": SHELL, "structuredOnly": true, "stage": DRAFTING}}); "a_drafted_call")]
#[test_case(json!({"caudra": {"toolName": SHELL, "structuredOnly": true, "stage": null}}); "a_change_of_stage")]
fn a_plain_client_is_not_sent_a_structured_update(meta: Value) {
    assert!(matches!(
        super::legacy(&update_line(CALL_UPDATE, Some(meta))),
        super::Legacy::Dropped
    ));
}

#[test_case(Some(json!({"caudra": {"toolName": SHELL, "plainOnly": true}})), true; "marked")]
#[test_case(Some(json!({"caudra": {"toolName": "plainOnly"}})), false; "a_tool_of_that_name")]
#[test_case(Some(json!({"caudra": {"structuredOnly": true}})), false; "marked_for_structured")]
#[test_case(None, false; "no_meta")]
fn only_a_marked_line_is_kept_from_structured_clients(meta: Option<Value>, kept: bool) {
    assert_eq!(super::plain_only(&update_line(CALL_UPDATE, meta)), kept);
}

fn numbered(lines: usize, last: &str) -> String {
    (0..lines)
        .map(|line| format!("line {line}\n"))
        .collect::<String>()
        + last
}

#[test_case(numbered(TAIL_LINES + 5, ""), TAIL_LINES ; "finished_rows")]
#[test_case(numbered(TAIL_LINES + 5, PROGRESS_ROW), TAIL_LINES ; "a_row_in_progress")]
#[test_case(numbered(3, ""), 3 ; "fewer_lines")]
fn a_shell_tail_keeps_its_last_lines(printed: String, lines: usize) {
    let tail = super::shell_tail(&printed);

    assert!(printed.ends_with(&tail));
    assert!(tail.starts_with(LINE_START));
    assert_eq!(tail.trim_end_matches('\n').lines().count(), lines);
}

#[test]
fn a_shell_tail_of_long_lines_starts_at_a_line_within_its_bytes() {
    let row = "x".repeat(PAGE_BYTES / LONG_ROWS_PER_PAGE) + "\n";
    let printed = row.repeat(LONG_ROWS_PER_PAGE * 2);

    let tail = super::shell_tail(&printed);

    assert!(tail.len() <= PAGE_BYTES);
    assert_eq!(tail.len() % row.len(), 0);
}

#[test_case("\u{1b}[31mred\u{1b}[0m\n", "red\n" ; "colour")]
#[test_case("\u{1b}]0;title\u{7}text\n", "text\n" ; "a_window_title")]
#[test_case("\u{1b}]8;;https://example.com\u{1b}\\link\u{1b}]8;;\u{1b}\\\n", "link\n" ; "a_hyperlink")]
#[test_case("\u{1b}(Bplain\u{1b}=\n", "plain\n" ; "charset_and_keypad")]
#[test_case("\u{1b}]0;title\u{9c}text\n", "text\n" ; "a_title_ended_by_a_single_character")]
#[test_case("done\nbuil\u{1b}[3", "done\nbuil" ; "a_sequence_still_being_written")]
#[test_case("done\n\u{1b}]8;;https://exa", "done\n" ; "a_link_still_being_written")]
fn a_shell_tail_holds_no_escape_sequence(printed: &str, shown: &str) {
    assert_eq!(super::shell_tail(printed), shown);
}

#[test]
fn a_shell_tail_of_exactly_its_bytes_keeps_its_first_row() {
    let row = "x".repeat(PAGE_BYTES / LONG_ROWS_PER_PAGE - 1) + "\n";
    let printed = row.repeat(LONG_ROWS_PER_PAGE);
    assert_eq!(printed.len(), PAGE_BYTES);

    assert_eq!(super::shell_tail(&printed), printed);
}

#[test_case(numbered(TAIL_LINES * 3, ""), TAIL_LINES * 3 ; "finished_rows")]
#[test_case(numbered(TAIL_LINES * 3, PROGRESS_ROW), TAIL_LINES * 3 + 1 ; "a_row_in_progress")]
#[test_case(String::new(), 0 ; "nothing")]
fn a_shell_output_counts_every_line_its_tail_leaves_out(printed: String, lines: usize) {
    let output = AgentEvent::ToolOutput {
        id: CALL.into(),
        content: printed,
    };

    assert_eq!(super::event(&output).unwrap()["lines"], lines);
}
