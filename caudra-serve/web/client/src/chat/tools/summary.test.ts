import { expect, test } from "bun:test"

import type { StructuredTool } from "@/acp/structured"
import { STATE_LABELS } from "@/chat/tools/model"
import { ALL_ABANDONED, SOME_FAILED, SOME_WENT_WRONG, workSummary, type WorkSummary } from "@/chat/tools/summary"
import type { Execution, ToolCallState, ToolItem } from "@/chat/types"
import { runAt } from "@/test/transcript"

const SECOND_MS = 1_000

function tool(toolName: string, execution: Execution = "succeeded", durationMs: number | null = 6 * SECOND_MS): ToolItem {
  const call: ToolCallState = {
    title: toolName,
    toolName,
    kind: null,
    ...runAt("completed"),
    execution,
    ...(durationMs === null ? {} : { durationMs }),
    content: [],
    rawInput: null,
    rawOutput: null,
    subagentId: null,
  }
  return { type: "tool", key: `tool:${toolName}`, id: toolName, early: null, call }
}

function abandoned(execution: Execution): ToolItem {
  const item = tool("shell", execution)
  return { ...item, call: { ...item.call, provenance: "abandoned" } }
}

function exited(): ToolItem {
  const item = tool("shell")
  const output = { Shell: { command: "false", stdout: "", stderr: "", exit_code: 1, signal: null, timed_out: false } }
  return { ...item, call: { ...item.call, structured: { output } as unknown as StructuredTool } }
}

test.each<[string, ToolItem[], string]>([
  ["a read, which shows no time", [tool("file_read")], "Read 1 file"],
  [
    "reads and commands, in a fixed order, timed by the commands alone",
    [tool("shell"), tool("file_read"), tool("file_read"), tool("shell"), tool("file_read")],
    "Read 3 files and ran 2 commands · 12s",
  ],
  ["searches counted as times", [tool("file_grep"), tool("file_glob")], "Searched twice"],
  ["three kinds listed with commas", [tool("file_read"), tool("webfetch"), tool("shell")], "Read 1 file, fetched 1 page and ran 1 command · 6.0s"],
  ["a call of no kind", [tool("file_read"), tool("something_new")], "Read 1 file and made 1 other call"],
  ["an MCP tool, which is timed", [tool("file_read"), tool("mcp__github__list_issues")], "Read 1 file and made 1 other call · 6.0s"],
  ["a failure", [tool("file_read"), tool("shell", "failed")], "Read 1 file and ran 1 command · 6.0s · 1 failed"],
  ["a cancellation", [tool("shell", "cancelled")], "Ran 1 command · 6.0s · 1 cancelled"],
  ["a command still running, with no time yet", [tool("file_read"), tool("shell", "running", null)], "Read 1 file and ran 1 command · 1 running"],
  ["commands that took under a second together", [tool("shell", "succeeded", 400), tool("shell", "succeeded", 500)], "Ran 2 commands"],
  ["short commands that add up to a second", [tool("shell", "succeeded", 600), tool("shell", "succeeded", 600)], "Ran 2 commands · 1.2s"],
  ["a command the server never timed", [tool("shell", "succeeded", null)], "Ran 1 command"],
  ["calls left behind, however they ended", [tool("file_read"), abandoned("succeeded"), abandoned("failed"), abandoned("cancelled")], "Read 1 file and ran 3 commands · 18s · 3 abandoned"],
])("%s", (_name, tools, text) => {
  expect(workSummary(tools).text).toBe(text)
})

test("a run counts what still runs and what failed, for the group to keep showing", () => {
  expect(workSummary([tool("shell", "running"), tool("shell", "failed"), tool("shell", "awaitingApproval")])).toMatchObject({ open: 2, failed: 1 })
})

test("a call left behind after it failed is no failure of the run", () => {
  expect(workSummary([tool("file_read"), abandoned("failed")])).toMatchObject({ failed: 0, state: { execution: "succeeded", label: STATE_LABELS.succeeded, problem: false } })
})

test.each<[string, ToolItem[], string]>([
  ["a command that exited non-zero", [tool("file_read"), exited()], "Read 1 file and ran 1 command · 6.0s · 1 exited non-zero"],
  ["calls waiting for approval", [tool("shell", "awaitingApproval", null)], "Ran 1 command · 1 waiting for approval"],
  ["calls being written", [tool("shell", "drafting", null)], "Ran 1 command · 1 being written"],
  ["calls queued", [tool("shell", "queued", null)], "Ran 1 command · 1 queued"],
  ["calls being cancelled, still running", [tool("shell", "cancelling", null)], "Ran 1 command · 1 running"],
])("%s", (_name, tools, text) => {
  expect(workSummary(tools).text).toBe(text)
})

test.each<[string, ToolItem[], Partial<WorkSummary["state"]>]>([
  ["only waiting for approval", [tool("file_read"), tool("shell", "awaitingApproval", null)], { execution: "awaitingApproval", label: STATE_LABELS.awaitingApproval, problem: false }],
  ["only being written", [tool("shell", "drafting", null)], { execution: "drafting", label: STATE_LABELS.drafting, problem: false }],
  ["only queued", [tool("shell", "queued", null)], { execution: "queued", label: STATE_LABELS.queued, problem: false }],
  ["running beside a wait", [tool("shell", "cancelling", null), tool("shell", "queued", null)], { execution: "running", label: STATE_LABELS.running, problem: false }],
  ["approval first of all", [tool("shell", "running", null), tool("shell", "awaitingApproval", null)], { execution: "awaitingApproval", label: STATE_LABELS.awaitingApproval, problem: false }],
  ["a finished run that went wrong", [tool("file_read"), exited()], { execution: "succeeded", label: SOME_WENT_WRONG, problem: true }],
  ["a finished run with a failure", [exited(), tool("shell", "failed")], { execution: "failed", label: SOME_FAILED, problem: false }],
  ["whose every call was left behind", [abandoned("succeeded"), abandoned("cancelled")], { execution: "succeeded", label: ALL_ABANDONED, problem: false, abandoned: true }],
  ["that succeeded beside a call left behind", [tool("file_read"), abandoned("succeeded")], { execution: "succeeded", label: STATE_LABELS.succeeded, problem: false, abandoned: false }],
])("a run %s draws that state", (_name, tools, state) => {
  expect(workSummary(tools).state).toMatchObject(state)
})
