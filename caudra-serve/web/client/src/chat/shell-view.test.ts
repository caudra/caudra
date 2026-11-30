import { describe, expect, test } from "bun:test"
import type { ToolCallStatus } from "@agentclientprotocol/sdk"

import type { BatchEntry } from "@/acp/structured"
import type { TaskReport } from "@/acp/tasks"
import { newConversation } from "@/chat/children/reconcile"
import { toolKey } from "@/chat/draft"
import { emptySession } from "@/chat/reducer"
import { STATE_LABELS } from "@/chat/tools/model"
import type { ChatSession, LiveTaskOutput, ToolItem } from "@/chat/types"
import { runAt } from "@/test/transcript"

import { opensOutput, shellCommand, shellOutputText, shellStanding, shownShell, type ShownShell } from "./shell-view"

const SESSION = "session"
const CHILD = "tsk_child"
const CALL = "call-1"
const TASK = "shell-7"
const COMMAND = "make test"
const TAIL = "first line\nsecond line\n"
const UPDATE_SAID = "all 12 suites passed"
const BATCH = "batch-1"
const NESTED = `${BATCH}:1`
const READ: BatchEntry = { tool: "file_read", effect: "read_only", summary: "src/main.rs", status: "Success" }
const SHELL: BatchEntry = { tool: "shell", effect: "mutating", summary: COMMAND, status: "Running", raw_input: { command: COMMAND } }

function shellItem(status: ToolCallStatus, output?: unknown): ToolItem {
  const call = { title: COMMAND, toolName: "shell", kind: "execute" as const, ...runAt(status), content: [], rawInput: { command: COMMAND }, rawOutput: null, subagentId: null, tail: TAIL, ...(output !== undefined && { structured: { output } as never }) }
  return { type: "tool", key: toolKey(CALL), id: CALL, early: null, call }
}

function endedSaying(said: string): ToolItem {
  const item = shellItem("completed")
  return { ...item, call: { ...item.call, content: [{ type: "content", content: { type: "text", text: said } }] } }
}

function report(fields: Partial<TaskReport>): TaskReport {
  return { sessionId: SESSION, taskId: TASK, toolCallId: CALL, command: COMMAND, ...fields }
}

function session(fields: Partial<ChatSession>): ChatSession {
  return { ...emptySession(SESSION, null), ...fields }
}

const LIVE: LiveTaskOutput = { invocationId: "inv-1", toolCallId: CALL, tail: TAIL, bytes: TAIL.length }

describe("what a session holds of a shell command", () => {
  test("a command in the session's own turn is its call there", () => {
    const item = shellItem("in_progress")

    const shown = shownShell(session({ entities: { [item.key]: item } }), { callId: CALL, lane: null })

    expect(shown).toEqual({ item, runner: null, nested: null, taskId: null, report: null, live: null })
  })

  test("a command a batch ran is its entry in the batch's row, with what it printed so far", () => {
    const batch = shellItem("in_progress")
    const runner: ToolItem = {
      ...batch,
      key: toolKey(BATCH),
      id: BATCH,
      call: { ...batch.call, toolName: "batch", childTails: { [NESTED]: TAIL }, structured: { output: { Batch: { entries: [READ, SHELL] } } } as never },
    }

    const shown = shownShell(session({ entities: { [runner.key]: runner } }), { callId: NESTED, lane: null })

    expect([shown.item, shown.runner === runner, shown.nested?.execution, shellCommand(shown), shellOutputText(shown)]).toEqual([null, true, "running", COMMAND, TAIL])
  })

  test("a call id no row of the conversation holds is none of its neighbours", () => {
    const item = shellItem("in_progress")

    const shown = shownShell(session({ entities: { [item.key]: item } }), { callId: "call-2", lane: null })

    expect([shown.item, shown.runner, shown.nested]).toEqual([null, null, null])
  })

  test("a subagent's command is read from the child's own conversation", () => {
    const item = shellItem("in_progress")
    const conversation = { ...newConversation(CHILD, null, null, false), shown: { ...emptySession(CHILD, null), entities: { [item.key]: item } } }

    const shown = shownShell(session({ childConversations: { [CHILD]: conversation } }), { callId: CALL, lane: CHILD })

    expect(shown.item).toBe(item)
  })

  test("a command moved to the background after its view opened is followed by its call to its task", () => {
    const item = shellItem("completed")
    const ran = session({ entities: { [item.key]: item, [`task:${TASK}`]: { type: "task", key: `task:${TASK}`, task: report({ state: "running" }) } }, taskOutputs: { [TASK]: LIVE } })

    const shown = shownShell(ran, { callId: CALL, lane: null })

    expect([shown.taskId, shown.live, shown.report?.state]).toEqual([TASK, LIVE, "running"])
  })

  test("a command moved to the background after its view opened is followed to its report once its task ended", () => {
    const item = shellItem("completed")
    const ended = session({ entities: { [item.key]: item, [`task:${TASK}`]: { type: "task", key: `task:${TASK}`, task: report({ state: "completed", exitCode: 0, output: "done" }) } } })

    const shown = shownShell(ended, { callId: CALL, lane: null })

    expect([shown.taskId, shown.live, shown.report?.output, shellOutputText(shown)]).toEqual([TASK, null, "done", "done"])
  })
})

describe("how a shell command stands", () => {
  const shown = (fields: Partial<ShownShell>): ShownShell => ({ item: null, runner: null, nested: null, taskId: null, report: null, live: null, ...fields })

  test.each([
    { name: "running in its turn", fields: { item: shellItem("in_progress") }, standing: { execution: "running", label: STATE_LABELS.running } },
    { name: "ended in its turn with an exit code", fields: { item: shellItem("failed", { Shell: { timed_out: false, signal: null, exit_code: 2 } }) }, standing: { execution: "failed", label: "Exit 2" } },
    { name: "running as a task the session has no report of yet", fields: { taskId: TASK }, standing: { execution: "running", label: STATE_LABELS.running } },
    { name: "ended as a task with an exit code", fields: { taskId: TASK, report: report({ state: "failed", exitCode: 1 }) }, standing: { execution: "failed", label: "Exit 1" } },
    { name: "ended well as a task, as the server words it", fields: { taskId: TASK, report: report({ state: "succeeded", exitCode: 0 }) }, standing: { execution: "succeeded", label: STATE_LABELS.succeeded } },
    { name: "timed out as a task", fields: { taskId: TASK, report: report({ state: "timed_out" }) }, standing: { execution: "failed", label: STATE_LABELS.failed } },
    { name: "stopped as a task", fields: { taskId: TASK, report: report({ state: "cancelled" }) }, standing: { execution: "cancelled", label: STATE_LABELS.cancelled } },
  ])("$name", ({ fields, standing }) => {
    expect(shellStanding(shown(fields))).toEqual(standing as never)
  })

  test.each([
    { name: "while it runs in its turn, what it printed so far", fields: { item: shellItem("in_progress") }, text: TAIL },
    { name: "once it ended in its turn, its output and errors", fields: { item: shellItem("completed", { Shell: { stdout: "out", stderr: "err" } }) }, text: "out\nerr" },
    { name: "while it runs as a task, its live tail", fields: { taskId: TASK, live: LIVE, item: shellItem("completed") }, text: TAIL },
    { name: "once its task ended, its report", fields: { taskId: TASK, report: report({ state: "completed", output: "done" }) }, text: "done" },
    { name: "once it ended with only what its last update said, that and never the tail before it", fields: { item: endedSaying(UPDATE_SAID) }, text: UPDATE_SAID },
  ])("its output to copy is, $name", ({ fields, text }) => {
    expect(shellOutputText(shown(fields))).toBe(text)
  })

  test("its command is its call's, else its task's", () => {
    expect([shellCommand(shown({ item: shellItem("in_progress") })), shellCommand(shown({ report: report({ command: "sleep 1" }) }))]).toEqual([COMMAND, "sleep 1"])
  })
})

test.each([
  { name: "a running shell call", call: shellItem("in_progress").call, opens: true },
  { name: "a shell call that waits for approval", call: { ...shellItem("pending").call, execution: "awaitingApproval" as const }, opens: false },
  { name: "another tool's call", call: { ...shellItem("in_progress").call, toolName: "file_read" }, opens: false },
])("$name opens its output: $opens", ({ call, opens }) => {
  expect(opensOutput(call)).toBe(opens)
})
