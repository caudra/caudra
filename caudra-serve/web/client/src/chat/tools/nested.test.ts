import { expect, test } from "bun:test"
import { readFileSync } from "node:fs"

import { structuredToolSchema, type BatchEntry, type CodeCall, type StructuredTool, type ToolOutput } from "@/acp/structured"
import { toolKey } from "@/chat/draft"
import { ABANDONED_FINISHED, PROVENANCE_LABELS, STATE_LABELS } from "@/chat/tools/model"
import type { OutputOf } from "@/chat/tools/output"
import type { Decision, Execution } from "@/chat/types"
import { GENERAL } from "@/spaces/api"
import refusals from "@/spaces/fixtures/refusals.json"
import { isBySpace, type SpaceRefusal } from "@/spaces/model"
import { refusalSchema } from "@/spaces/refusal"

import { batchCalls, refusalsOf, rowRunner, nestedHeader, nestedOpened, parsedOutput, snippetCalls, snippetEnding, snippetSource, snippetUnobserved } from "./nested"

const BATCH = "batch-1"
const SNIPPET = "code-1"
const SHELL: BatchEntry = { tool: "shell", effect: "mutating", summary: "cargo build", status: "Running" }
const READ: BatchEntry = { tool: "file_read", effect: "read_only", summary: "src/main.rs", status: "Success" }
const PLAIN = { Plain: { text: "done" } }
const HOST: CodeCall = { server: "files", tool: "read", input: {}, status: "success" }

test.each<[BatchEntry["status"], boolean | undefined, Execution]>([
  ["Drafting", undefined, "drafting"],
  ["Pending", undefined, "queued"],
  ["AwaitingApproval", undefined, "awaitingApproval"],
  ["Running", undefined, "running"],
  ["Success", undefined, "succeeded"],
  ["Error", undefined, "failed"],
  ["Error", true, "unknown"],
])("a batch entry %s (revised %p) draws %s", (status, revised, execution) => {
  expect(batchCalls([{ ...READ, status, revised }], rowRunner({ key: toolKey(BATCH), id: BATCH }))[0].execution).toBe(execution)
})

test("each batch entry runs under the batch's row and its own child id, with the decisions about it alone", () => {
  const about = (subject: string) => ({ subject }) as Decision
  const calls = batchCalls([SHELL, READ], rowRunner({ key: toolKey(BATCH), id: BATCH }), [about(`${BATCH}:1`), about("turn")])
  expect(calls.map((call) => call.ranBy)).toEqual([
    { key: `tool:${BATCH}`, id: `${BATCH}:0` },
    { key: `tool:${BATCH}`, id: `${BATCH}:1` },
  ])
  expect(calls.map((call) => call.decisions?.length)).toEqual([0, 1])
  expect(calls.map((call) => call.opened)).toEqual([true, false])
  expect(batchCalls([SHELL], undefined)[0]).not.toHaveProperty("ranBy")
})

test("each host call of a snippet carries the decisions about its own full id, and none where none are given", () => {
  const about = (subject: string) => ({ subject }) as Decision
  const runner = { key: `tool:${BATCH}`, id: `${BATCH}:0` }
  const calls = snippetCalls([HOST, HOST], runner, [about(`${BATCH}:0:1`), about(`${BATCH}:1`), about(BATCH)])
  expect(calls.map((call) => call.decisions?.map((decision) => decision.subject))).toEqual([[], [`${BATCH}:0:1`]])
  expect(snippetCalls([HOST], runner)[0]).not.toHaveProperty("decisions")
})

test.each<[BatchEntry["status"], string]>([
  ["Success", ABANDONED_FINISHED],
  ["Error", PROVENANCE_LABELS.abandoned],
])("an abandoned %s entry reads %s, never as failed", (status, said) => {
  const [call] = batchCalls([{ ...READ, status, provenance: "abandoned" }], rowRunner({ key: toolKey(BATCH), id: BATCH }))
  expect(nestedHeader(call, null)).toMatchObject({ abandoned: true, state: said, tone: null })
})

test("a failed child reads failed and shows open", () => {
  const [failed] = batchCalls([{ ...READ, status: "Error" }], rowRunner({ key: toolKey(BATCH), id: BATCH }))
  expect(nestedHeader(failed, null)).toMatchObject({ tone: "failed", qualifier: STATE_LABELS.failed, target: READ.summary })
  expect(nestedOpened(failed, null)).toBe(true)
})

test("a nested output parses where it reads as one, and is null otherwise", () => {
  expect(parsedOutput(PLAIN)).toEqual(PLAIN)
  expect(parsedOutput({ Unknown: {} })).toBeNull()
  expect(parsedOutput(undefined)).toBeNull()
})

test("a child holding a todo list shows open", () => {
  const [call] = batchCalls([READ], rowRunner({ key: toolKey(BATCH), id: BATCH }))
  expect(nestedOpened(call, { TodoList: [] })).toBe(true)
  expect(nestedOpened(call, PLAIN)).toBe(false)
})

test.each<[CodeCall, Partial<ReturnType<typeof snippetCalls>[number]>]>([
  [HOST, { tool: "files.read", execution: "succeeded", target: "files.read" }],
  [{ ...HOST, title: "Read a file", status: "running" }, { execution: "running", target: "Read a file" }],
  [{ ...HOST, status: "refused", failure: "not allowed" }, { execution: "failed", qualifier: "Refused", error: "not allowed" }],
  [{ ...HOST, output: { blocks: [] } }, { output: { Mcp: { blocks: [] } } }],
])("a host call reads as a nested call", (call, expected) => {
  const [nested] = snippetCalls([call], rowRunner({ key: toolKey(SNIPPET), id: SNIPPET }))
  expect(nested).toMatchObject({ ...expected, ranBy: { key: `tool:${SNIPPET}`, id: `${SNIPPET}:0` } })
})

test("a call run inside a nested call keeps the outermost call's row and its whole id", () => {
  const [nested] = snippetCalls([HOST], { key: `tool:${BATCH}`, id: `${BATCH}:0` })
  expect(nested.ranBy).toEqual({ key: `tool:${BATCH}`, id: `${BATCH}:0:0` })
})

test.each<[Parameters<typeof snippetEnding>[0], string | null]>([
  [{ status: "running" }, null],
  [{ status: "completed" }, null],
  [{ status: "cancelled" }, "Cancelled"],
  [{ status: "raised", kind: "TypeError", message: "x is undefined" }, "Threw TypeError: x is undefined"],
  [{ status: "timed_out", after_secs: 30 }, "Timed out after 30s"],
])("a snippet that ended %p says %p", (outcome, said) => {
  expect(snippetEnding(outcome)).toBe(said)
})

const NOT_FOUND = { name: "TypeError", message: "no such issue", code: "not_found" }
test.each<[Parameters<typeof snippetUnobserved>[0], string | null]>([
  [undefined, null],
  [{ rejections: [NOT_FOUND] }, "1 unawaited rejection: TypeError (not_found): no such issue"],
  [{ rejections: [{ name: "Error", message: "late" }], more: 2 }, "3 unawaited rejections: Error: late"],
])("a snippet that let %p reject unawaited says %p", (unobserved, said) => {
  expect(snippetUnobserved(unobserved)).toBe(said)
})

test.each([
  [{ code: "return 1" }, "return 1"],
  [{ code: 1 }, ""],
  [null, ""],
])("a snippet's source from input %p is %p", (input, source) => {
  expect(snippetSource(input)).toBe(source)
})

const outputIn = (file: string) => structuredToolSchema.parse(JSON.parse(readFileSync(new URL(`../../../../src/chat/fixtures/structured/${file}`, import.meta.url), "utf8"))).output
const REFUSED = outputIn("refused.json") as { Plain: OutputOf<"Plain"> }
const SNIPPET_REFUSED = outputIn("code-refused.json") as { Code: OutputOf<"Code"> }
const SHEET_CALL = SNIPPET_REFUSED.Code.calls![0]!
const blocks = (item: string): SpaceRefusal => ({ refusal: "blocked", part: "tool", item, by: { space: { id: GENERAL, name: "General" } } })
const SHELL_BLOCKED = { refusal: blocks("shell"), text: 'The space "General" blocks the tool shell' }
const SHEET_BLOCKED = { refusal: blocks("sheet:set"), text: 'The space "General" blocks the tool sheet:set' }
const batchOf = (...outputs: ToolOutput[]): ToolOutput => ({ Batch: { text: "", entries: outputs.map((output) => ({ ...SHELL, status: "Error", output: output as BatchEntry["output"] })) } })
const HOSTED_CALL = { ...SHEET_CALL, refusal: undefined, hosted: { tool: "shell", effect: "mutating", output: REFUSED } } as CodeCall
const snippetOf = (...calls: CodeCall[]): ToolOutput => ({ Code: { code: "", calls, outcome: { status: "completed" } } })

test.each<[string, StructuredTool["output"], ReturnType<typeof refusalsOf>]>([
  ["a call", REFUSED, [SHELL_BLOCKED]],
  ["a snippet", SNIPPET_REFUSED, [SHEET_BLOCKED]],
  ["a snippet that went on to try the same again", snippetOf({ ...SHEET_CALL, error: "An older error" }, HOSTED_CALL, SHEET_CALL), [SHEET_BLOCKED, SHELL_BLOCKED]],
  ["a snippet whose tool carries the refusal in its output too", snippetOf({ ...HOSTED_CALL, ...SHELL_BLOCKED, error: SHELL_BLOCKED.text }), [SHELL_BLOCKED]],
  ["a batch", batchOf(PLAIN, REFUSED, REFUSED, SNIPPET_REFUSED), [SHELL_BLOCKED, SHEET_BLOCKED]],
  ["a call whose output is not loaded", outputIn("deferred-refused.json"), [{ refusal: SHELL_BLOCKED.refusal }, { refusal: SHEET_BLOCKED.refusal }]],
])("what a space refused of %s is told once each, with its last error", (_, output, told) => {
  expect(refusalsOf({ structured: { output } })).toEqual(told)
})

const lua_provenance = { plugin: "deploy", contract: "1", error_restore_allowed: true }

test.each<[string, StructuredTool | undefined]>([
  ["a call without an output", undefined],
  ["words that only read like a refusal", { output: { Plain: { text: SHELL_BLOCKED.text } } }],
  ["another state", { output: { Plain: { text: SHELL_BLOCKED.text, state: { refusal: SHELL_BLOCKED.text } } } }],
  ["the state a plugin wrote", { output: { Plain: { ...REFUSED.Plain, lua_provenance } } }],
  ["the state a plugin wrote in a batch", { output: batchOf({ Plain: { ...REFUSED.Plain, lua_provenance } }) }],
])("%s tells of nothing a space refused", (_, structured) => {
  expect(refusalsOf({ structured })).toEqual([])
})

test("only what a space refused is told, and nothing that a task, an agent or no limit at all refused", () => {
  const all = refusals.map((refusal) => refusalSchema.parse(refusal))
  const told = refusalsOf({ structured: { output: batchOf(...all.map((refusal) => ({ Plain: { text: "", state: { refusal } } }))) } })
  expect(told.map(({ refusal }) => refusal)).toEqual(all.filter(isBySpace))
  expect(new Set(told.map(({ refusal }) => refusal.refusal))).toEqual(new Set(["blocked", "blocked_call", "not_read_only", "outside_projects", "paused", "unpriced"]))
})
