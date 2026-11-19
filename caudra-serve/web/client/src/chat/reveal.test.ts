import { expect, test } from "bun:test"
import type { SessionUpdate } from "@agentclientprotocol/sdk"

import { vendorCardKey } from "@/chat/children/vendor/ids"
import { emptySession, reduce } from "@/chat/reducer"
import { childOf, lastRowOf, newestShell, revealKeys, type ChatTarget } from "@/chat/reveal"
import { deriveRows } from "@/chat/timeline"
import type { ChatEvent, ChatSession } from "@/chat/types"

const READ_CARD = { collapsed: true, compact: false, write: false, row: true, live: null, label: "Reading" }
const CHILD = "tsk_child"

function says(update: SessionUpdate): ChatEvent {
  return { type: "update", update }
}

const prompt = (id: string): ChatEvent => says({ sessionUpdate: "user_message_chunk", messageId: id, content: { type: "text", text: "Do it." } })
const reply = (id: string): ChatEvent => says({ sessionUpdate: "agent_message_chunk", messageId: id, content: { type: "text", text: "Done." } })
const shell = (id: string): ChatEvent => says({ sessionUpdate: "tool_call", toolCallId: id, title: `shell ${id}`, kind: "execute", status: "in_progress", _meta: { caudra: { toolName: "shell" } } })
const read = (id: string): ChatEvent => says({ sessionUpdate: "tool_call", toolCallId: id, title: `file_read ${id}`, kind: "read", status: "in_progress", _meta: { caudra: { toolName: "file_read", card: READ_CARD } } })
const done = (id: string): ChatEvent => says({ sessionUpdate: "tool_call_update", toolCallId: id, status: "completed" })
const task = (taskId: string, state?: string): ChatEvent => ({ type: "background-task", report: { sessionId: "s", taskId, command: "build", ...(state === undefined ? {} : { state }) } })

function session(...events: ChatEvent[]): ChatSession {
  return reduce(emptySession("s", null), events)
}

test("a subagent is found at the call that started it", () => {
  const started = { ...session(prompt("u1"), says({ sessionUpdate: "tool_call", toolCallId: "delegate", title: "task", status: "in_progress" })), delegations: { delegate: CHILD } }

  expect(revealKeys(started, { kind: "subagent", id: CHILD })).toEqual(["tool:delegate"])
})

test("a subagent a batch started is found at the batch", () => {
  const batch = says({ sessionUpdate: "tool_call", toolCallId: "batch", title: "Batching 2 tools", status: "in_progress", _meta: { caudra: { toolName: "batch" } } })
  const started = { ...session(prompt("u1"), batch), delegations: { "batch:1": CHILD } }

  expect(revealKeys(started, { kind: "subagent", id: CHILD })).toEqual(["tool:batch"])
  expect(revealKeys(started, { kind: "shell", shell: { call_id: "batch:0" } })).toEqual(["tool:batch"])
})

test("a subagent no call started is found at its own card", () => {
  const spawned = session(prompt("u1"), { type: "subagent", report: { sessionId: "s", subagentId: CHILD, state: "working" } })

  expect(revealKeys(spawned, { kind: "subagent", id: CHILD })).toEqual([vendorCardKey(CHILD)])
  expect(revealKeys(spawned, { kind: "subagent", id: "tsk_other" })).toEqual([])
})

test("shells are the running shell calls and the background commands that have not ended", () => {
  const working = session(
    prompt("u1"), shell("finished"), done("finished"), shell("running"), read("reading"),
    task("job"), task("queued", "queued"), task("built", "completed")
  )

  expect(revealKeys(working, { kind: "shell", shell: null })).toEqual(["tool:running", "task:job", "task:queued"])
})

test.each([
  ["its call", { call_id: "running" }, ["tool:running"]],
  ["its background task, then its call", { call_id: "started", task: "job" }, ["task:job", "tool:started"]],
  ["its subagent's call", { call_id: "inside", subagent: CHILD }, ["tool:delegate"]],
  ["every running shell when the chat has not shown it yet", { call_id: "unseen" }, ["tool:running", "task:job"]],
])("a named shell is found at %s", (_name, named, keys) => {
  const working = {
    ...session(prompt("u1"), says({ sessionUpdate: "tool_call", toolCallId: "delegate", title: "task", status: "in_progress" }), shell("started"), done("started"), task("job"), shell("running")),
    delegations: { delegate: CHILD },
  }

  expect(revealKeys(working, { kind: "shell", shell: named })).toEqual(keys)
})

test("the newest shell a status names is the last it lists", () => {
  expect(newestShell({ running_shells: [{ call_id: "older" }, { call_id: "newer", task: "job" }] })).toEqual({ call_id: "newer", task: "job" })
  expect(newestShell({})).toBeNull()
  expect(newestShell(undefined)).toBeNull()
})

test.each([
  [{ kind: "subagent", id: CHILD }, CHILD],
  [{ kind: "shell", shell: { call_id: "inside", subagent: CHILD } }, CHILD],
  [{ kind: "shell", shell: { call_id: "own" } }, null],
  [{ kind: "shell", shell: null }, null],
] satisfies [ChatTarget, string | null][])("%o opens the conversation %p", (target, child) => {
  expect(childOf(target)).toBe(child)
})

test("the last row that shows one of the keys is found, inside a run of calls too", () => {
  const rows = deriveRows(null, session(prompt("u1"), read("r1"), read("r2"), reply("a1"), shell("s1"))).rows

  expect(lastRowOf(rows, ["tool:r2"])).toBe(1)
  expect(lastRowOf(rows, ["tool:r1", "tool:s1"])).toBe(3)
  expect(lastRowOf(rows, ["tool:gone"])).toBe(-1)
})
