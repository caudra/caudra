import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"

import { pageTranscript } from "@/chat/children/reconcile"
import { itemsOf } from "@/chat/reducer"
import {
  taskGuideResultSchema,
  taskListResultSchema,
  taskTranscriptResultSchema
} from "@/sessions/meta"
import {
  agentBudget,
  elapsed,
  guidanceError,
  guideTransition,
  lineage,
  MAX_GUIDANCE_BYTES,
  nextDelivery,
  stopTaskText,
  type Delivery,
  branchRuns,
  selectedTask,
  selectsTask,
  selectsWorkflow,
  stateText,
  taskAgent,
  taskState
} from "./model"

const fixture = (name: string) =>
  JSON.parse(
    readFileSync(new URL(`../../../src/sessions/fixtures/acp/${name}.json`, import.meta.url), "utf8")
  )
const list = taskListResultSchema.parse(fixture("task-list-result"))
const task = list.tasks[0]
const page = taskTranscriptResultSchema.parse(fixture("task-transcript-result"))

describe("orchestration projection of R9 fixtures", () => {
  test("groups descendants by invocation, independent of arrival order", () => {
    const parent = {
      ...task,
      task_id: "parent",
      invocation_id: "invocation-3",
      owner: { kind: "main" }
    }
    const grandchild = {
      ...task,
      task_id: "grandchild",
      invocation_id: "last",
      owner: { kind: "child", invocation_id: task.invocation_id }
    }
    const tree = lineage([grandchild, task, parent])
    expect(tree.map((node) => node.task.task_id)).toEqual(["parent"])
    expect(tree[0].children[0].task).toBe(task)
    expect(tree[0].children[0].children[0].task).toBe(grandchild)
  })
  test("missing and cyclic parents never hide work or recurse forever", () => {
    expect(lineage([task])[0].missingParent).toBe(true)
    const cycle = {
      ...task,
      task_id: "parent",
      invocation_id: "invocation-3",
      owner: { kind: "child", invocation_id: task.invocation_id }
    }
    expect(lineage([task, cycle]).map((node) => node.task.task_id)).toEqual([
      task.task_id,
      "parent"
    ])
  })
  test.each([
    { name: "a running grandchild keeps its settled branch running", state: "running", runs: true },
    { name: "a settled branch has nothing running", state: "completed", runs: false },
  ])("$name", ({ state, runs }) => {
    const parent = { ...task, task_id: "parent", invocation_id: "invocation-3", owner: { kind: "main" }, state: "completed" }
    const child = { ...task, state: "completed", owner: { kind: "child", invocation_id: parent.invocation_id } }
    const grandchild = { ...task, task_id: "grandchild", invocation_id: "last", owner: { kind: "child", invocation_id: task.invocation_id }, state }
    expect(branchRuns(lineage([parent, child, grandchild])[0])).toBe(runs)
  })
  test.each([
    [8, 3, 37.5, 5],
    [0, 0, 0, 0],
    [2, 3, 100, 0]
  ])("budget %i with %i admitted stays bounded", (limit, used, percent, remaining) => {
    expect(
      agentBudget({
        ...list.workflows[0],
        agent_budget: limit,
        usage: { agents_admitted: used, tokens_used: 0 }
      })
    ).toEqual({ limit, used, percent, remaining })
  })
  test("transcript refresh replaces generated IDs, not message text", () => {
    const first = pageTranscript(page, 0)
    const refreshed = pageTranscript(
      { ...page, updates: page.updates.map((update) => ({ ...update, messageId: "regenerated" })) },
      0
    )
    expect(itemsOf(refreshed)).toEqual(itemsOf(first))
    expect(itemsOf(first).map((item) => item.type === "message" && item.text)).toEqual([
      "Also cover the error path.",
      "Done."
    ])
    expect(itemsOf(pageTranscript(page, 50))[0].key).not.toBe(itemsOf(first)[0].key)
  })
  test("transcript preserves multiple chunks of one message and distinct messages", () => {
    const message = page.updates[1]
    const result = pageTranscript(
      { ...page, updates: [message, message, { ...message, messageId: "other" }] },
      0
    )
    expect(itemsOf(result).map((item) => item.type === "message" && item.text)).toEqual([
      "Done.Done.",
      "Done."
    ])
  })
  test("a task no listed agent runs has no agent", () => {
    expect(taskAgent(task, [])).toBeUndefined()
  })
  test("elapsed time freezes when settled", () => {
    expect(elapsed({ ...task, state: "completed" }, 0)).toBe("1m 0s")
    expect(elapsed({ ...task, duration_ms: 1200 }, 0)).toBe("1s")
  })
})

describe("guide and replace", () => {
  test("a running task stands as its live child does: cancelling once it stops, settled once it ends", () => {
    const agent = {
      id: task.task_id,
      label: task.label,
      state: "working" as const,
      durationMs: 10,
      tokens: null,
      activity: null,
      error: null
    }
    expect(taskState(task, agent)).toBe(task)
    expect(taskState(task, { ...agent, stopping: true }).state).toBe("cancelling")
    const settled = { ...task, state: "cancelled" }
    expect(taskState(settled, { ...agent, stopping: true })).toBe(settled)
    expect(taskState(task, { ...agent, state: "stopped" })).toEqual({ ...task, state: "cancelled", duration_ms: 10 })
    expect(taskState(task, { ...agent, state: "completed" }).state).toBe("completed")
    expect(taskState(task, { ...agent, state: "failed" }).state).toBe("failed")
  })
  test("replace requires confirmation and cannot double-submit", () => {
    const confirmation = guideTransition(
      { kind: "editing" },
      { type: "submit", text: "Change direction", interrupt: true }
    )
    expect(confirmation.kind).toBe("confirming")
    expect(guideTransition(confirmation, { type: "cancel" }).kind).toBe("editing")
    const sending = guideTransition(confirmation, { type: "confirm" })
    expect(sending.kind).toBe("sending")
    expect(guideTransition(sending, { type: "submit", text: "Again", interrupt: false })).toBe(
      sending
    )
    expect(guideTransition({ kind: "editing" }, { type: "confirm" }).kind).toBe("editing")
  })
  test("guide sends directly and reports the server's result or refusal", () => {
    expect(
      guideTransition({ kind: "editing" }, { type: "submit", text: "Keep going", interrupt: false })
        .kind
    ).toBe("sending")
    const result = taskGuideResultSchema.parse(fixture("task-guide-result"))
    expect(
      guideTransition({ kind: "sending" }, { type: "sent", guidance: result.guidance })
    ).toEqual({ kind: "sent", guidance: result.guidance })
    expect(guideTransition({ kind: "sending" }, { type: "failed", error: "Task settled" })).toEqual(
      { kind: "editing", error: "Task settled" }
    )
  })
  test("rejects whitespace and measures UTF-8 bytes", () => {
    expect(guidanceError(" \n")).not.toBeNull()
    expect(guidanceError("é".repeat(MAX_GUIDANCE_BYTES / 2))).toBeNull()
    expect(guidanceError("é".repeat(MAX_GUIDANCE_BYTES / 2 + 1))).not.toBeNull()
  })
})

describe("a Tasks panel link", () => {
  const listed = { task_id: "tsk_review", invocation_id: "inv_0vkjvr2phecyyz4a0pmkzqbyq8" }
  const run = { run_id: "run_release" }

  test.each(["tsk_review", "review", "inv_0vkjvr2phecyyz4a0pmkzqbyq8", "4Qm8Mfo2VLLqDxkCzGtGv3"])("selects the task from %s", (selection) => {
    expect(selectsTask(listed, selection)).toBe(true)
  })

  test("an invocation selects its own run, and a task id its newest", () => {
    const newest = { ...task, ...listed }
    const older = { ...newest, invocation_id: "inv_older", created_at: newest.created_at - 1 }
    const runs = [older, newest]
    expect(selectedTask(runs, older.invocation_id)).toBe(older)
    expect(selectedTask(runs, listed.task_id)).toBe(newest)
    expect(selectedTask(runs, "tsk_other")).toBeUndefined()
  })

  test.each(["tsk_other", "other", "1111111111111111"])("leaves the task for %s", (selection) => {
    expect(selectsTask(listed, selection)).toBe(false)
  })

  test.each([
    ["workflow:run_release", true],
    ["workflow:release", true],
    ["workflow:other", false],
    ["run_release", false],
  ] as const)("selects the workflow from %s: %p", (selection, selects) => {
    expect(selectsWorkflow(run, selection)).toBe(selects)
  })
})

test.each<[Delivery, number, Delivery]>([
  ["sent", 0, "sent"],
  ["sent", 1, "waiting"],
  ["waiting", 2, "waiting"],
  ["waiting", 0, "taken"],
  ["taken", 1, "taken"],
])("guidance %s with %d waiting becomes %s", (delivery, waiting, next) => {
  expect(nextDelivery(delivery, waiting)).toBe(next)
})

test.each<["shell" | "agent", string, boolean, string]>([
  ["shell", "running", false, "Stop task"],
  ["shell", "running", true, "Stopping…"],
  ["agent", "running", false, "Cancel subagent"],
  ["agent", "cancelling", false, "Cancelling…"],
])("a %s task that is %s says how it stops", (kind, state, busy, text) => {
  expect(stopTaskText({ kind, state }, busy)).toBe(text)
})

test.each([
  ["timed_out", "timed out"],
  ["cancelling", "Cancelling"],
  ["running", "running"]
])("the badge for %p reads %p", (state, text) => {
  expect(stateText(state)).toBe(text)
})
