import { expect, test } from "bun:test"

import { NEEDS_ANSWER, NEEDS_SECRET, TURN_CANCELLED, TURN_FAILED, TURN_FINISHED, turnAnnouncement } from "#web/chat/announce"
import { emptySession, STOPPED_TEXT } from "@/chat/reducer"
import type { ChatSession } from "@/chat/types"
import { sessionOf } from "@/test/transcript"

const REPLY = "The fixture says hello."
const RUNNING = { promptId: "prompt-1" }
const ASK = {} as ChatSession["asks"][number]
const SECRET: ChatSession["asks"][number] = {
  kind: "question",
  requestId: 2,
  nativeId: "secret",
  message: "API token",
  questions: [{ question: "API token", header: "Token", options: [], multiple: false, optional: false, default: [], answer: { kind: "secret", name: "API_TOKEN" } }],
  source: null,
  subagentId: null
}
const idle = emptySession("session-1", "/project")
const replied = sessionOf([
  { type: "message", key: "user-1", role: "user", text: "Read the fixture." },
  { type: "message", key: "agent-1", role: "agent", text: REPLY },
  { type: "message", key: "thought-1", role: "thought", text: "Thinking after the reply." }
])
const ERROR = "The provider refused the request."
const ended = (ended: "error" | "stopped", text: string) =>
  sessionOf([
    { type: "message", key: "user-1", role: "user", text: "Read the fixture." },
    { type: "message", key: "agent-1", role: "agent", text: REPLY },
    { type: "notice", key: "notice-1", text, ended }
  ])
const failed = ended("error", ERROR)
const stopped = ended("stopped", STOPPED_TEXT)

test.each<[string, ChatSession, boolean, number, string | null]>([
  ["streaming says nothing", { ...replied, turn: RUNNING }, true, 0, null],
  ["a turn that ends reads the reply", replied, true, 0, `${TURN_FINISHED} ${REPLY}`],
  ["a turn that ends without a reply says it finished", idle, true, 0, TURN_FINISHED],
  ["an idle session that changes says nothing", replied, false, 0, null],
  [
    "a new question asks for an answer",
    { ...idle, turn: RUNNING, asks: [ASK] },
    true,
    0,
    NEEDS_ANSWER
  ],
  [
    "a new secret asks for a secret",
    { ...idle, turn: RUNNING, asks: [ASK, SECRET] },
    true,
    1,
    NEEDS_SECRET
  ],
  [
    "a question already announced says nothing",
    { ...idle, turn: RUNNING, asks: [ASK] },
    true,
    1,
    null
  ],
  ["a turn that ends in an error says so and why", failed, true, 0, `${TURN_FAILED} ${ERROR}`],
  ["a turn that was stopped says it was cancelled", stopped, true, 0, TURN_CANCELLED]
])("%s", (_, session, wasRunning, hadAsks, said) => {
  expect(turnAnnouncement(session, wasRunning, hadAsks)).toBe(said)
})
