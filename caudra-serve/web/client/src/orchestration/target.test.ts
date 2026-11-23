import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"

import { newConversation } from "@/chat/children/reconcile"
import { listedChild } from "@/chat/children/session"
import { emptySession } from "@/chat/reducer"
import type { ChatSession } from "@/chat/types"
import { taskListResultSchema } from "@/sessions/meta"

import { runKey, type Task } from "./model"
import { actionTaskId, childTarget, conversationKey, conversationOf, listedSubagent, pastRun, pastRunOf, taskOfKey } from "./target"

const PARENT = "parent"
const OLDER_INVOCATION = "invocation-6"
const ROW_LABEL = "Fixing the flaky test"

const fixture = taskListResultSchema.parse(JSON.parse(readFileSync(new URL("../../../src/sessions/fixtures/acp/task-list-result.json", import.meta.url), "utf8"))).tasks[0]
const running: Task = { ...fixture, state: "running" }
const settled: Task = { ...fixture, state: "completed" }
const pastKey = runKey({ taskId: fixture.task_id, invocationId: fixture.invocation_id })

function holding(rowId: string | null, heldInvocation?: string): ChatSession {
  const session = emptySession(PARENT, null)
  const subagents = rowId === null ? [] : [{ ...listedChild(fixture), id: rowId, label: ROW_LABEL }]
  if (heldInvocation === undefined) return { ...session, subagents }
  const held = newConversation(rowId ?? fixture.task_id, null, null, true)
  return { ...session, subagents, childConversations: { [held.subagentId]: { ...held, history: { ...held.history, invocationId: heldInvocation } } } }
}

describe("the conversation a task opens", () => {
  test.each([
    { name: "a running task opens its live child", task: running, session: holding(fixture.invocation_id), transcripts: false, expected: fixture.invocation_id },
    { name: "a settled task whose child the page holds opens that child", task: settled, session: holding(fixture.task_id), transcripts: false, expected: fixture.task_id },
    { name: "a settled task the page never saw opens its past run", task: settled, session: holding(null), transcripts: true, expected: pastKey },
    { name: "a settled task the page never saw opens nothing without transcripts", task: settled, session: holding(null), transcripts: false, expected: null },
    { name: "a settled task whose held conversation is an older run opens its past run", task: settled, session: holding(fixture.task_id, OLDER_INVOCATION), transcripts: true, expected: pastKey },
    { name: "a settled task whose held conversation is that run opens it", task: settled, session: holding(fixture.task_id, fixture.invocation_id), transcripts: true, expected: fixture.task_id },
    { name: "a shell task opens none", task: { ...running, kind: "shell" }, session: holding(null), transcripts: true, expected: null },
  ])("$name", ({ task, session, transcripts, expected }) => {
    expect(conversationOf(task, session, transcripts)).toBe(expected)
  })

  test("a past run is read by its invocation and takes no action", () => {
    const target = childTarget(PARENT, settled, holding(null))

    expect(conversationKey(target)).toBe(pastKey)
    expect(pastRun(target)).toEqual({ taskId: fixture.task_id, invocationId: fixture.invocation_id })
    expect(pastRunOf(settled, pastKey)).toEqual(pastRun(target))
    expect(actionTaskId(target)).toBeNull()
  })

  test("the current run follows the task and acts on it", () => {
    const target = childTarget(PARENT, running, holding(fixture.invocation_id))

    expect(conversationKey(target)).toBe(fixture.invocation_id)
    expect(pastRun(target)).toBeUndefined()
    expect(pastRunOf(running, fixture.invocation_id)).toBeUndefined()
    expect(actionTaskId(target)).toBe(fixture.task_id)
  })

  test("a listed subagent is its live child's row while current, else the task's own", () => {
    expect(listedSubagent(holding(fixture.invocation_id), running).label).toBe(ROW_LABEL)
    expect(listedSubagent(holding(fixture.task_id, OLDER_INVOCATION), settled)).toEqual(listedChild(settled))
  })

  test("a key names its past run, else the newest run of its task", () => {
    const older: Task = { ...settled, invocation_id: OLDER_INVOCATION, created_at: settled.created_at - 1 }
    const tasks = [settled, older]

    expect(taskOfKey(tasks, runKey({ taskId: older.task_id, invocationId: older.invocation_id }))).toBe(older)
    expect(taskOfKey(tasks, fixture.task_id)).toBe(settled)
    expect(taskOfKey(tasks, OLDER_INVOCATION)).toBe(older)
    expect(taskOfKey(tasks, "elsewhere")).toBeUndefined()
  })
})
