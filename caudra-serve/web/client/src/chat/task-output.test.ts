import { expect, test } from "bun:test"
import { readFileSync } from "node:fs"

import { structuredEventNotificationSchema } from "@/acp/structured"
import type { TaskOutput } from "@/acp/tasks"
import { emptySession, reduce } from "@/chat/reducer"
import { liveCallOutput, liveTaskOutput, taskOutputNotification } from "@/chat/task-output"
import type { ChatEvent } from "@/chat/types"

const SESSION = "s1"
const DIR = "/proj"
const TASK = "shell-cargo"
const CALL = "toolu_shell"
const SUBAGENT = "tsk_explore-1"
const RUNNING = "running"
const fixtures = new URL("../../../src/sessions/fixtures/acp/", import.meta.url)
const fixture = (name: string): unknown => JSON.parse(readFileSync(new URL(name, fixtures), "utf8"))

const output = (tail: string, state = RUNNING): TaskOutput =>
  ({ taskId: TASK, invocationId: "invocation-1", toolCallId: CALL, subagentId: SUBAGENT, state, tail, bytes: tail.length })
const pushed = (told: TaskOutput): ChatEvent => ({ type: "structured", notification: taskOutputNotification(SESSION, told) })

test("a running shell's latest output is kept by its task and found by the call that started it", () => {
  const session = reduce(emptySession(SESSION, DIR), [pushed(output("Compiling")), pushed(output("Compiling\nFinished"))])
  expect(liveTaskOutput(session, TASK)?.tail).toBe("Compiling\nFinished")
  expect(liveCallOutput(session, CALL, SUBAGENT)?.taskId).toBe(TASK)
  expect(liveCallOutput(session, CALL)).toBeNull()
})

test("a shell's output is dropped once it ends, by its own output or by its task's report", () => {
  const running = reduce(emptySession(SESSION, DIR), [pushed(output("Compiling"))])
  expect(liveTaskOutput(reduce(running, [pushed(output("done", "succeeded"))]), TASK)).toBeNull()
  const reported: ChatEvent = { type: "background-task", report: { sessionId: SESSION, taskId: TASK, state: "failed" } }
  expect(liveTaskOutput(reduce(running, [reported]), TASK)).toBeNull()
})

test("the server's push is kept as the chat reads it", () => {
  const event = structuredEventNotificationSchema.parse(fixture("task-output-event.json"))
  const session = reduce(emptySession(SESSION, DIR), [{ type: "structured", notification: event }])
  expect(liveTaskOutput(session, TASK)?.tail).toBe("Compiling caudra")
})
