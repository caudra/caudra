import { expect, test } from "bun:test"
import type { SessionUpdate } from "@agentclientprotocol/sdk"

import { emptySession, reduce } from "@/chat/reducer"
import type { ChatEvent } from "@/chat/types"

const SESSION = "s1"
const DIR = "/proj"
const PROMPT = "p1"
const OTHER_PROMPT = "p2"
const STOPPED_TEXT = "Stopped."

function chunk(messageId: string, text: string): ChatEvent {
  const update: SessionUpdate = {
    sessionUpdate: "agent_message_chunk",
    messageId,
    content: { type: "text", text },
  }
  return { type: "update", update }
}

test("chunks of one message join, and another message starts its own", () => {
  const session = reduce(emptySession(SESSION, DIR), [chunk("m1", "Hel"), chunk("m1", "lo"), chunk("m2", "Bye")])

  expect(session.items.map((item) => (item.type === "message" ? item.text : ""))).toEqual(["Hello", "Bye"])
})

test("a turn ends only for its own prompt, and a cancelled one says so", () => {
  const running = reduce(emptySession(SESSION, DIR), [
    { type: "prompt-sent", promptId: PROMPT, text: "hi", steer: false },
  ])

  const stale = reduce(running, [{ type: "turn-ended", promptId: OTHER_PROMPT, stopReason: "end_turn", error: null }])
  const ended = reduce(running, [{ type: "turn-ended", promptId: PROMPT, stopReason: "cancelled", error: null }])

  expect(stale.turn).toEqual({ promptId: PROMPT })
  expect(ended.turn).toBeNull()
  expect(ended.items.at(-1)).toMatchObject({ type: "notice", text: STOPPED_TEXT })
})

test("a steer joins the running turn without replacing it", () => {
  const session = reduce(emptySession(SESSION, DIR), [
    { type: "turn-started", promptId: PROMPT },
    { type: "prompt-sent", promptId: OTHER_PROMPT, text: "also this", steer: true },
  ])

  expect(session.turn).toEqual({ promptId: PROMPT })
  expect(session.items).toHaveLength(1)
})

test("a reset clears the transcript and live state but keeps the pickers", () => {
  const configOptions = [
    {
      id: "mode",
      name: "Mode",
      type: "select" as const,
      currentValue: "build",
      options: [{ value: "build", name: "Build" }],
    },
  ]
  const session = reduce(emptySession(SESSION, DIR), [
    { type: "config", configOptions },
    chunk("m1", "Hello"),
    { type: "turn-started", promptId: PROMPT },
    { type: "reset" },
  ])

  expect(session.items).toEqual([])
  expect(session.turn).toBeNull()
  expect(session.configOptions).toEqual(configOptions)
})
