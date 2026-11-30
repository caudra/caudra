import { expect, test } from "bun:test"

import type { BatchEntry, CodeCall } from "@/acp/structured"
import { toolKey } from "@/chat/draft"
import { ABANDONED_FINISHED, PROVENANCE_LABELS, STATE_LABELS } from "@/chat/tools/model"
import type { Decision, Execution } from "@/chat/types"

import { batchCalls, rowRunner, nestedHeader, nestedOpened, parsedOutput, snippetCalls, snippetEnding, snippetSource, snippetUnobserved } from "./nested"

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
