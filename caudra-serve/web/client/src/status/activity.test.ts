import { expect, test } from "bun:test"
import type { SessionUpdate } from "@agentclientprotocol/sdk"

import { emptySession, reduce } from "@/chat/reducer"
import type { Ask, ChatEvent, ChatSession } from "@/chat/types"
import {
  activityOf,
  AWAITING_ANSWER,
  AWAITING_APPROVAL,
  AWAITING_SECRET,
  READY,
  STOPPING_TURN,
  THINKING,
  WORKING,
  WRITING,
  type Activity,
} from "@/status/activity"

const COMMAND = "bun test"
const SHELL_CARD = { collapsed: false, compact: false, write: false, row: false, live: null, label: "Shell", family: "shell", verbs: { plain: "Run", present: "Running", past: "Ran" } }
const PERMISSION: Ask = { kind: "permission", requestId: 1, toolCall: { toolCallId: "c1" }, options: [] }
const QUESTION: Ask = { kind: "question", requestId: 2, nativeId: "q", message: "Which?", questions: [], source: null, subagentId: null }
const SECRET: Ask = { ...QUESTION, requestId: 3, questions: [{ question: "Token?", header: "Token", options: [], multiple: false, optional: false, default: [], answer: { kind: "secret", name: "TOKEN" } }] }

const says = (update: SessionUpdate): ChatEvent => ({ type: "update", update })
const started: ChatEvent = { type: "turn-started", promptId: "p1" }
const prompt = says({ sessionUpdate: "user_message_chunk", messageId: "u1", content: { type: "text", text: "Test it." } })
const thought = says({ sessionUpdate: "agent_thought_chunk", messageId: "t1", content: { type: "text", text: "Hmm." } })
const reply = says({ sessionUpdate: "agent_message_chunk", messageId: "a1", content: { type: "text", text: "Running." } })
const call = says({ sessionUpdate: "tool_call", toolCallId: "c1", title: "shell", status: "in_progress", rawInput: { command: COMMAND }, _meta: { caudra: { toolName: "shell", card: SHELL_CARD } } })
const done = says({ sessionUpdate: "tool_call_update", toolCallId: "c1", status: "completed" })

function session(...events: ChatEvent[]): ChatSession {
  return reduce({ ...emptySession("s", null), readiness: "ready" }, events)
}

test.each<[string, ChatSession, Activity]>([
  ["an idle session is ready", session(prompt), { kind: "ready", text: READY }],
  ["a turn that has said nothing yet works", session(prompt, started), { kind: "working", text: WORKING }],
  ["a turn thinking", session(prompt, started, thought), { kind: "working", text: THINKING }],
  ["a turn writing its answer", session(prompt, started, reply), { kind: "working", text: WRITING }],
  ["a running call names itself as its header does", session(prompt, started, reply, call), { kind: "working", text: `Running ${COMMAND}` }],
  ["a call that settled no longer counts", session(prompt, started, call, done), { kind: "working", text: WORKING }],
  ["a stop asked for", session(prompt, started, call, { type: "stop-requested" }), { kind: "stopping", text: STOPPING_TURN }],
  ["a stop refused works on", session(prompt, started, call, { type: "stop-requested" }, { type: "stop-refused" }), { kind: "working", text: `Running ${COMMAND}` }],
  ["an approval outranks all", { ...session(prompt, started, call), asks: [QUESTION, PERMISSION] }, { kind: "waiting", text: AWAITING_APPROVAL }],
  ["a question waits for an answer", { ...session(prompt, started), asks: [QUESTION] }, { kind: "waiting", text: AWAITING_ANSWER }],
  ["a secret waits for a secret", { ...session(prompt, started), asks: [QUESTION, SECRET] }, { kind: "waiting", text: AWAITING_SECRET }],
  ["an approval outranks a secret", { ...session(prompt, started), asks: [SECRET, PERMISSION] }, { kind: "waiting", text: AWAITING_APPROVAL }],
])("%s", (_name, shown, activity) => {
  expect(activityOf(shown)).toEqual(activity)
})
