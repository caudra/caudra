import { describe, expect, test } from "bun:test"

import type { CardHints, StructuredTool } from "@/acp/structured"
import type { CountFact, RowFacts } from "@/chat/count-facts"
import { TODO_TOOL } from "@/chat/todos/model"
import { BLANK_CLOCK, callFile, DETAIL_LABELS, exactEstimate, headerOf, isFailure, opensWide, PROBLEM_LABELS, problemOf, PROVENANCE_LABELS, ARGUMENTS_CHANGED, RESULT_TOKENS, STARTED_LABELS, STATE_LABELS, tierOf, toolDetails, type HeaderParts, type Problem, type Tier } from "@/chat/tools/model"
import type { Execution, OutcomeDetail, Provenance, ToolCallState } from "@/chat/types"
import { runAt } from "@/test/transcript"

const STARTED_AT = 1_000
const TOOK_MS = 2_500
const COMMAND = "bun test"
const VERBS = { plain: "Run", present: "Running", past: "Ran" }
const SHELL_CARD: CardHints = { collapsed: false, compact: false, write: false, row: false, live: null, label: "Shell", family: "shell", verbs: VERBS, window: true }
const READ_CARD: CardHints = { collapsed: true, compact: false, write: false, row: true, live: null, label: "Read", family: "file_read", verbs: { plain: "Read", present: "Reading", past: "Read" } }
const WRITE_CARD: CardHints = { ...READ_CARD, collapsed: false, row: false, write: true, family: "file_write", label: "Write" }
const TODO_CARD: CardHints = { ...READ_CARD, collapsed: false, row: false, family: TODO_TOOL, label: "Update" }
const COLLAPSED_TODO_CARD: CardHints = { ...TODO_CARD, collapsed: true, row: true }
const NO_FILES = "No files found"
const EDIT_VERBS = { plain: "Edit", present: "Editing", past: "Edited" }
const CALL_ID = "call-7"
const MCP_TOOL = "mcp__github__list_issues"
const TOOL_FACT: CountFact = { label: DETAIL_LABELS.tool, value: "shell" }
const CALL_FACT: CountFact = { label: DETAIL_LABELS.call, value: CALL_ID }
const TOOK_FACT: CountFact = { label: DETAIL_LABELS.took, value: "2.5s" }
const started = (value: string): CountFact => ({ label: DETAIL_LABELS.started, value })

function shell(overrides: Partial<ToolCallState> = {}, structured: StructuredTool = { card: SHELL_CARD }): ToolCallState {
  return {
    title: "shell",
    toolName: "shell",
    kind: null,
    ...runAt("completed"),
    content: [],
    rawInput: { command: COMMAND },
    rawOutput: null,
    subagentId: null,
    structured,
    ...overrides,
  }
}

function shellOutput(fields: Record<string, unknown>): StructuredTool {
  return { card: SHELL_CARD, output: { Shell: { command: COMMAND, stdout: "", stderr: "", exit_code: 0, signal: null, timed_out: false, ...fields } } } as unknown as StructuredTool
}

function header(execution: Execution, more: Partial<ToolCallState> = {}): HeaderParts {
  return headerOf(shell({ execution, startedAt: STARTED_AT, durationMs: TOOK_MS, ...more }))
}

describe("a call's header", () => {
  test.each<[Execution, string, string | null, HeaderParts["tone"], HeaderParts["clock"]]>([
    ["drafting", "Shell", STATE_LABELS.drafting, null, BLANK_CLOCK],
    ["queued", "Run", STATE_LABELS.queued, null, BLANK_CLOCK],
    ["awaitingApproval", "Run", STATE_LABELS.awaitingApproval, "attention", BLANK_CLOCK],
    ["running", "Running", null, null, { since: STARTED_AT }],
    ["cancelling", "Running", STATE_LABELS.cancelling, null, { since: STARTED_AT }],
    ["succeeded", "Ran", null, null, { ms: TOOK_MS }],
    ["failed", "Run", STATE_LABELS.failed, "failed", { ms: TOOK_MS }],
    ["cancelled", "Run", STATE_LABELS.cancelled, null, { ms: TOOK_MS }],
    ["unknown", "Run", STATE_LABELS.unknown, null, { ms: TOOK_MS }],
  ])("%s says %s, qualified %p", (execution, verb, qualifier, tone, clock) => {
    const parts = header(execution)

    expect(parts).toMatchObject({ execution, state: STATE_LABELS[execution], verb, target: COMMAND, literal: true, qualifier, tone, clock })
  })

  test.each<[string, Partial<ToolCallState>, StructuredTool, HeaderParts["clock"]]>([
    ["a running read", { toolName: "file_read", execution: "running" }, { card: READ_CARD }, null],
    ["a finished read", { toolName: "file_read" }, { card: READ_CARD }, null],
    ["a running MCP tool", { toolName: MCP_TOOL, execution: "running" }, {}, { since: STARTED_AT }],
    ["a finished MCP tool", { toolName: MCP_TOOL }, {}, { ms: TOOK_MS }],
  ])("only a kind that can run long shows its time: %s shows %p", (_name, overrides, structured, clock) => {
    expect(headerOf(shell({ execution: "succeeded", startedAt: STARTED_AT, durationMs: TOOK_MS, ...overrides }, structured)).clock).toEqual(clock)
  })

  test.each<[Provenance, HeaderParts["chips"]]>([
    ["ordinary", []],
    ["early", ["early"]],
    ["adopted", []],
    ["abandoned", []],
  ])("a %s call carries the chips %p", (provenance, chips) => {
    expect(header("succeeded", { provenance }).chips).toEqual(chips)
  })

  test.each<Execution>(["succeeded", "failed", "cancelled"])("a call left behind after it %s reads as abandoned, never as failed", (execution) => {
    const parts = header(execution, { provenance: "abandoned" })

    expect(parts).toMatchObject({ execution, abandoned: true, state: PROVENANCE_LABELS.abandoned, qualifier: PROVENANCE_LABELS.abandoned, tone: null, clock: { ms: TOOK_MS } })
    expect(isFailure(shell({ execution, provenance: "abandoned" }))).toBe(false)
  })

  test("a call whose arguments changed after it ran says so beside a clean result", () => {
    expect(header("succeeded", { provenance: "adopted", revised: true })).toMatchObject({ qualifier: ARGUMENTS_CHANGED, tone: null, chips: [] })
  })

  test.each<[OutcomeDetail, string]>([
    ["denied", "Denied"],
    ["timeout", "Timed out"],
    ["invalidInput", "Invalid input"],
    ["notFound", "Not found"],
    ["other", STATE_LABELS.failed],
  ])("a call that failed as %s says %s", (outcome, qualifier) => {
    expect(header("failed", { outcome }).qualifier).toBe(qualifier)
  })

  test("a command that exited badly names its exit code, and a clean one says nothing more", () => {
    expect(headerOf(shell({ execution: "failed" }, shellOutput({ exit_code: 2 }))).qualifier).toBe("Exit 2")
    expect(headerOf(shell({ execution: "succeeded" }, shellOutput({ exit_code: 0 }))).qualifier).toBeNull()
  })

  test.each<[string, StructuredTool, Problem, string]>([
    ["a command that exited non-zero", shellOutput({ exit_code: 1 }), "exited", "Exit 1"],
    ["a command stopped by a signal", shellOutput({ exit_code: null, signal: 9 }), "signalled", "Signal 9"],
    ["a command that timed out", shellOutput({ exit_code: null, timed_out: true }), "timedOut", PROBLEM_LABELS.timedOut.state],
    ["an MCP result marked as an error", { output: { Mcp: { content: [], is_error: true } } } as unknown as StructuredTool, "toolError", PROBLEM_LABELS.toolError.state],
  ])("%s is a problem told in the warning colour, not a failure", (_name, structured, problem, qualifier) => {
    const parts = headerOf(shell({ execution: "succeeded" }, structured))

    expect(parts).toMatchObject({ execution: "succeeded", problem, tone: "warning", qualifier, state: PROBLEM_LABELS[problem].state })
  })

  test("a clean exit and an MCP result without an error are no problem", () => {
    expect(problemOf(shell({ execution: "succeeded" }, shellOutput({ exit_code: 0 })))).toBeNull()
    expect(problemOf(shell({ execution: "succeeded" }, { output: { Mcp: { content: [] } } } as unknown as StructuredTool))).toBeNull()
  })

  test("a search that found nothing is told in the warning colour", () => {
    const empty = shell({ execution: "succeeded", toolName: "file_glob", title: "src/**/*.rs" }, { output: { Plain: { text: NO_FILES } } } as StructuredTool)

    expect(headerOf(empty).tone).toBe("warning")
  })

  test("the target drops a verb its title repeats, and reads the command where the title only names the tool", () => {
    expect(header("succeeded").target).toBe(COMMAND)
    expect(headerOf(shell({ title: "Ran cargo check", execution: "succeeded" })).target).toBe("cargo check")
  })

  test("a start that clears the title keeps the target its preview named", () => {
    const preview = { preview: COMMAND, size: null, body: null, roster: null, todos: null, patch: null, delegations: [], complete: false }

    expect(headerOf(shell({ title: "", rawInput: undefined, execution: "running" }, { card: SHELL_CARD, preview })).target).toBe(COMMAND)
  })

  test.each<[string, Record<string, unknown>, string]>([
    ["file_read", { filePath: "fixture.txt" }, "fixture.txt"],
    ["file_grep", { pattern: "useDelegated", path: "src" }, "useDelegated"],
    ["file_glob", { pattern: "**/*.ts" }, "**/*.ts"],
    ["file_index", { path: "src/chat" }, "src/chat"],
    ["source_code_refs", { symbol: "useDelegated", path: "src" }, "useDelegated"],
    ["source_code_context", { task: "where a child is linked", path: "src" }, "where a child is linked"],
    ["websearch", { query: "ratatui", path: "ignored" }, "ratatui"],
    ["webfetch", { url: "https://example.com", path: "ignored" }, "https://example.com"],
  ])("a replayed %s call titled only by its tool names what its arguments name", (toolName, rawInput, target) => {
    expect(headerOf(shell({ title: toolName, toolName, rawInput }, { card: READ_CARD })).target).toBe(target)
  })

  test("the server's preview names the target before the arguments do", () => {
    const preview = { preview: "src/main.rs", size: null, body: null, roster: null, todos: null, patch: null, delegations: [], complete: true }

    expect(headerOf(shell({ title: "", toolName: "file_read", rawInput: { filePath: "/abs/src/main.rs", command: COMMAND } }, { card: READ_CARD, preview })).target).toBe("src/main.rs")
  })

  test.each<[string, string]>([
    ["the tool's whole name", "guarded_mock"],
    ["a word of the tool's name", "mock"],
  ])("a title that is %s is never the target", (_name, title) => {
    const parts = headerOf(shell({ title, toolName: "guarded_mock", rawInput: {} }, { card: { ...READ_CARD, label: "guarded_mock", family: null, verbs: null } }))

    expect(parts.target).toBe("")
  })

  test("a title that is a word of the tool's name gives way to what the arguments name", () => {
    const card = { ...READ_CARD, label: "guarded_mock", family: null, verbs: null }

    expect(headerOf(shell({ title: "mock", toolName: "guarded_mock", rawInput: { path: "src" } }, { card })).target).toBe("src")
  })

  test.each<[string, Record<string, unknown>, string]>([
    ["file_grep", { pattern: "grep" }, "grep"],
    ["file_grep", { pattern: "file" }, "file"],
    ["source_code_refs", { symbol: "source" }, "source"],
    ["source_code_refs", { symbol: "code" }, "code"],
    ["source_code_refs", { symbol: "refs" }, "refs"],
    ["file_read", { filePath: "read" }, "read"],
    ["shell", { command: "shell" }, "shell"],
  ])("a %s call whose argument reads like a word of the tool's name keeps it as its target", (toolName, rawInput, target) => {
    expect(headerOf(shell({ title: toolName, toolName, rawInput }, { card: READ_CARD })).target).toBe(target)
  })

  test("a preview that reads like a word of the tool's name stays the target", () => {
    const preview = { preview: "read", size: null, body: null, roster: null, todos: null, patch: null, delegations: [], complete: true }

    expect(headerOf(shell({ title: "", toolName: "file_read", rawInput: {} }, { card: READ_CARD, preview })).target).toBe("read")
  })

  test("a target left after the verb that only names the tool is no target", () => {
    const card = { ...READ_CARD, label: "Ran", family: null, verbs: null }

    expect(headerOf(shell({ title: "Ran mock", toolName: "guarded_mock", rawInput: {} }, { card })).target).toBe("")
  })

  test.each<[string, Execution, string]>([
    ["code", "succeeded", "Ran code"],
    ["code", "running", "Running code"],
    ["file_read", "succeeded", "Read"],
  ])("a %s call the server sends no verbs for reads, %s, as the registry inflects it", (toolName, execution, verb) => {
    expect(headerOf(shell({ toolName, execution }, {})).verb).toBe(verb)
  })

  test("an edit the model is still writing reads in the present, never as done", () => {
    const card: CardHints = { ...WRITE_CARD, family: "file_edit", label: EDIT_VERBS.past, verbs: EDIT_VERBS }

    expect(headerOf(shell({ toolName: "file_edit", execution: "drafting" }, { card })).verb).toBe(EDIT_VERBS.present)
  })

  test("a call with no hints reads its tool name as its verb", () => {
    expect(headerOf(shell({ toolName: "mcp__github__list_issues", title: "" }, {})).verb).toBe("List issues")
  })
})

describe("a call's tier", () => {
  test.each<[string, ToolCallState, Tier]>([
    ["a running windowed call", shell({ execution: "running" }), "window"],
    ["a settled windowed call", shell({ execution: "succeeded" }), "row"],
    ["a failed read, whatever its hints", shell({ execution: "failed" }, { card: READ_CARD }), "card"],
    ["a failed read the response left behind", shell({ execution: "failed", provenance: "abandoned" }, { card: READ_CARD }), "row"],
    ["a read whose arguments changed after it ran", shell({ execution: "succeeded", provenance: "adopted", revised: true }, { card: READ_CARD }), "card"],
    ["a read", shell({ execution: "succeeded" }, { card: READ_CARD }), "row"],
    ["a write", shell({ execution: "succeeded" }, { card: WRITE_CARD }), "card"],
    ["a report", shell({ execution: "succeeded" }, { card: { ...READ_CARD, collapsed: false, family: "report_to_parent" } }), "card"],
    ["a diff", shell({ execution: "succeeded" }, { output: { Diff: { path: "a", before: "", after: "" } } } as unknown as StructuredTool), "card"],
    ["a todo list", shell({ toolName: TODO_TOOL, execution: "succeeded" }, { card: TODO_CARD }), "card"],
    ["a todo list the model is still writing, before its card", shell({ toolName: TODO_TOOL, execution: "drafting" }, {}), "card"],
    ["a todo list the reader keeps collapsed", shell({ toolName: TODO_TOOL, execution: "succeeded" }, { card: COLLAPSED_TODO_CARD }), "row"],
    ["a failed todo list the reader keeps collapsed", shell({ toolName: TODO_TOOL, execution: "failed" }, { card: COLLAPSED_TODO_CARD }), "card"],
    ["a batch", shell({ toolName: "batch", execution: "succeeded" }, { card: { ...READ_CARD, collapsed: false, family: "batch" } }), "card"],
    ["a batch still running", shell({ toolName: "batch", execution: "running" }, { card: { ...READ_CARD, collapsed: false, family: "batch" } }), "card"],
    ["a collapsed batch", shell({ toolName: "batch", execution: "running" }, { card: { ...READ_CARD, family: "batch" }, output: { Batch: { entries: [{ tool: "file_read", effect: "read_only", summary: "a", status: "Running" }], text: "" } } }), "row"],
    ["a collapsed batch that started a subagent", shell({ toolName: "batch", execution: "running" }, { card: { ...READ_CARD, family: "batch" }, output: { Batch: { entries: [{ tool: "task", effect: "orchestrator", summary: "a", status: "Running" }], text: "" } } }), "card"],
    ["answered questions", shell({ toolName: "question", execution: "succeeded" }, { output: { Answers: [] } }), "card"],
    ["answered questions the reader keeps collapsed", shell({ toolName: "question", execution: "succeeded" }, { card: READ_CARD, output: { Answers: [] } }), "row"],
  ])("%s takes the %s tier", (_name, call, tier) => {
    expect(tierOf(call)).toBe(tier)
  })

  test("only a write, a window or a todo list takes the wider size class, decided before the call settles", () => {
    expect(opensWide(shell())).toBe(true)
    expect(opensWide(shell({}, { card: WRITE_CARD }))).toBe(true)
    expect(opensWide(shell({ toolName: TODO_TOOL, execution: "drafting" }, {}))).toBe(true)
    expect(opensWide(shell({ toolName: TODO_TOOL }, { card: COLLAPSED_TODO_CARD }))).toBe(false)
    expect(opensWide(shell({}, { card: READ_CARD }))).toBe(false)
  })
})

describe("a result's annotation and estimate", () => {
  test.each<[string, Pick<StructuredTool, "annotation" | "resultTokens">, string | null]>([
    ["what it holds, then the estimate", { annotation: "209 lines · ~2.1k tokens", resultTokens: 2_134 }, "209 lines"],
    ["parts before the estimate kept whole", { annotation: "1 message · 3 withheld · ~40 tokens", resultTokens: 40 }, "1 message · 3 withheld"],
    ["only the estimate", { annotation: "~584k tokens", resultTokens: 584_000 }, null],
    ["an estimate of one token", { annotation: "1 line · ~1 token", resultTokens: 1 }, "1 line"],
    ["a last part that is no estimate kept", { annotation: "12 files · 3 skipped", resultTokens: 340 }, "12 files · 3 skipped"],
    ["a text with no separator and no estimate kept", { annotation: "12 files", resultTokens: 340 }, "12 files"],
    ["an estimate the card drew from its output", { annotation: null, resultTokens: 340 }, null],
    ["no estimate, whatever the text says", { annotation: "20 lines · ~3 tokens" }, "20 lines · ~3 tokens"],
    ["a call saved by an older build", { annotation: null }, null],
  ])("%s", (_, said, annotation) => {
    expect(headerOf(shell({}, { card: READ_CARD, ...said })).annotation).toBe(annotation)
  })

  test.each<[number, string]>([
    [1, "~1 token"],
    [340, "~340 tokens"],
    [2_134, "~2,134 tokens"],
  ])("%d tokens read exactly as %s", (tokens, exact) => {
    expect(exactEstimate(tokens)).toBe(exact)
  })
})

describe("what a call's details say", () => {
  test.each<[string, Partial<ToolCallState>, string | undefined, RowFacts]>([
    ["an ordinary call", { durationMs: TOOK_MS }, CALL_ID, { facts: [TOOK_FACT, TOOL_FACT, CALL_FACT], notes: [] }],
    ["a call with no time yet", {}, CALL_ID, { facts: [TOOL_FACT, CALL_FACT], notes: [] }],
    [
      "a call whose result states an estimate",
      { durationMs: TOOK_MS, structured: { card: SHELL_CARD, resultTokens: 2_134 } },
      CALL_ID,
      { facts: [TOOK_FACT, { label: DETAIL_LABELS.result, value: "~2,134 tokens" }, TOOL_FACT, CALL_FACT], notes: [RESULT_TOKENS] },
    ],
    ["an early call", { provenance: "early" }, CALL_ID, { facts: [started(STARTED_LABELS.early), TOOL_FACT, CALL_FACT], notes: [] }],
    ["an early call still running, which its chip marks", { provenance: "early", execution: "running" }, CALL_ID, { facts: [TOOL_FACT, CALL_FACT], notes: [] }],
    ["an adopted call still running", { provenance: "adopted", execution: "running" }, CALL_ID, { facts: [TOOL_FACT, CALL_FACT], notes: [] }],
    ["an adopted call", { provenance: "adopted" }, CALL_ID, { facts: [started(STARTED_LABELS.adopted), TOOL_FACT, CALL_FACT], notes: [] }],
    ["a revised adoption", { provenance: "adopted", revised: true }, CALL_ID, { facts: [started(STARTED_LABELS.revised), TOOL_FACT, CALL_FACT], notes: [] }],
    ["an abandoned call, whose body says how", { provenance: "abandoned" }, CALL_ID, { facts: [TOOL_FACT, CALL_FACT], notes: [] }],
    ["an MCP call, by its raw name", { toolName: MCP_TOOL }, CALL_ID, { facts: [{ label: DETAIL_LABELS.tool, value: MCP_TOOL }, CALL_FACT], notes: [] }],
    ["a call inside a batch, which has no id", {}, undefined, { facts: [TOOL_FACT], notes: [] }],
    ["a call with nothing known", { toolName: null }, undefined, { facts: [], notes: [] }],
  ])("%s", (_name, overrides, id, details) => {
    expect(toolDetails(shell(overrides), id)).toEqual(details)
  })
})

describe("the file a call names", () => {
  test.each<[string, Pick<ToolCallState, "kind" | "rawInput">, string | null]>([
    ["file_read's filePath", { kind: "read", rawInput: { filePath: "src/a.ts", offset: 3 } }, "src/a.ts"],
    ["file_edit's filePath", { kind: "edit", rawInput: { filePath: "b.md", oldString: "a", newString: "b" } }, "b.md"],
    ["no file for file_index's path, which can name a directory", { kind: "read", rawInput: { path: "src" } }, null],
    ["no file for a file_path spelling", { kind: "edit", rawInput: { file_path: "c.md" } }, null],
    ["no file for a search", { kind: "search", rawInput: { filePath: "src" } }, null],
    ["no file for an empty filePath", { kind: "read", rawInput: { filePath: "" } }, null],
    ["no file for a filePath that is no string", { kind: "read", rawInput: { filePath: 1 } }, null],
    ["no file without arguments", { kind: "read", rawInput: null }, null],
  ])("%s", (_name, call, file) => {
    expect(callFile(call)).toBe(file)
  })
})
