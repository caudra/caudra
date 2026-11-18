import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"

import {
  btwEndedSchema,
  btwStartedSchema,
  btwUpdateSchema,
  type BtwEnded,
  type BtwUpdate
} from "@/acp/btw"
import {
  btwRunning,
  EMPTY_THREAD,
  reduceBtw,
  TERMINAL_ASKER,
  type BtwAction,
  type BtwThread
} from "@/btw/reducer"

const fixture = (name: string): unknown =>
  JSON.parse(readFileSync(new URL(`../../../src/chat/fixtures/acp/${name}`, import.meta.url), "utf8"))
const UPDATES: BtwUpdate[] = btwUpdateSchema.array().parse(fixture("btw-update.json"))
const [ANSWERED, CANCELLED, FAILED]: BtwEnded[] = btwEndedSchema
  .array()
  .parse(fixture("btw-ended.json"))
const STARTED = btwStartedSchema.parse(fixture("btw-started.json"))
const ASIDE_ID = ANSWERED.asideId
const KEY = "local"
const QUESTION = "what does the retry loop back off to?"
const NOT_YET =
  "this session has sent no request since it opened here: send a prompt first, then ask"

function run(actions: BtwAction[], thread: BtwThread = EMPTY_THREAD): BtwThread {
  return actions.reduce(reduceBtw, thread)
}

const asked: BtwAction[] = [
  { type: "asked", key: KEY, question: QUESTION },
  { type: "accepted", key: KEY, asideId: ASIDE_ID }
]
const updates: BtwAction[] = UPDATES.map((update) => ({ type: "update", update }))

describe("side question thread", () => {
  test("streams thinking, a tool step that only moves forward, and text", () => {
    const thread = run([...asked, ...updates, ...updates.slice(1, 2)])
    expect(thread.exchanges).toEqual([
      {
        key: KEY,
        question: QUESTION,
        asideId: ASIDE_ID,
        runId: STARTED.runId,
        threadId: STARTED.threadId,
        outcome: "pending",
        steps: [
          { type: "thinking", text: "Looking for the loop" },
          {
            type: "tool",
            toolCallId: "toolu_01",
            tool: "file_read",
            status: "completed",
            summary: "src/retry.rs"
          },
          { type: "text", text: "Thirty seconds, doubling from one." }
        ]
      }
    ])
    expect(btwRunning(thread)).toBe(true)
  })

  test("joins text deltas into one step", () => {
    const text = UPDATES.find((update) => update.type === "text")!
    const thread = run([
      ...asked,
      { type: "update", update: text },
      { type: "update", update: { ...text, text: " Then it stops." } }
    ])
    expect(thread.exchanges[0].steps).toEqual([
      { type: "text", text: `${text.text} Then it stops.` }
    ])
  })

  test("an answer with nothing streamed shows the answer", () => {
    const [exchange] = run([...asked, { type: "ended", ended: ANSWERED }]).exchanges
    expect(exchange.outcome).toBe("answered")
    expect(exchange.steps).toEqual([{ type: "text", text: ANSWERED.answer! }])
  })

  test("an answer after streamed text keeps the text", () => {
    const thread = run([...asked, ...updates, { type: "ended", ended: ANSWERED }])
    expect(thread.exchanges[0].steps.filter((step) => step.type === "text")).toHaveLength(1)
    expect(btwRunning(thread)).toBe(false)
  })

  test.each([
    ["cancelled", CANCELLED, undefined],
    ["failed", FAILED, FAILED.error]
  ])("a %s question keeps what streamed", (outcome, ended, error) => {
    const [exchange] = run([...asked, ...updates.slice(0, 1), { type: "ended", ended }]).exchanges
    expect(exchange.outcome).toBe(outcome as BtwEnded["outcome"])
    expect(exchange.error).toBe(error)
    expect(exchange.steps).toHaveLength(1)
  })

  test("a refusal fails the question with the server's words", () => {
    const thread = run([
      { type: "asked", key: KEY, question: QUESTION },
      { type: "refused", key: KEY, error: NOT_YET }
    ])
    expect(thread.exchanges[0]).toMatchObject({ outcome: "failed", error: NOT_YET, asideId: null })
    expect(btwRunning(thread)).toBe(false)
  })

  test("steps that arrive before the answer to the ask join the question", () => {
    const thread = run([
      { type: "asked", key: KEY, question: QUESTION },
      ...updates.slice(0, 1),
      { type: "accepted", key: KEY, asideId: ASIDE_ID }
    ])
    expect(thread.exchanges).toHaveLength(1)
    expect(thread.exchanges[0]).toMatchObject({
      question: QUESTION,
      asideId: ASIDE_ID,
      steps: [{ type: "thinking" }]
    })
  })

  test("a question asked elsewhere shows with its asker, run and thread", () => {
    const [exchange] = run([
      { type: "started", started: STARTED },
      ...updates,
      { type: "ended", ended: ANSWERED }
    ]).exchanges
    expect(exchange).toMatchObject({
      question: STARTED.question,
      from: STARTED.controller!.label,
      runId: STARTED.runId,
      threadId: STARTED.threadId,
      outcome: "answered"
    })
  })

  test("a question the terminal asked names the terminal", () => {
    const { controller: _, ...started } = STARTED
    const [exchange] = run([{ type: "started", started }]).exchanges
    expect(exchange.from).toBe(TERMINAL_ASKER)
  })

  test("a question heard only after it started shows without its text", () => {
    const [exchange] = run([...updates, { type: "ended", ended: ANSWERED }]).exchanges
    expect(exchange).toMatchObject({ question: null, asideId: ASIDE_ID, outcome: "answered" })
  })

  test("this tab's question heard starting before its answer stays its own", () => {
    const thread = run([
      { type: "asked", key: KEY, question: QUESTION },
      { type: "started", started: STARTED },
      { type: "accepted", key: KEY, asideId: ASIDE_ID, runId: STARTED.runId }
    ])
    expect(thread.exchanges).toHaveLength(1)
    expect(thread.exchanges[0]).toMatchObject({ key: KEY, threadId: STARTED.threadId })
    expect(thread.exchanges[0].from).toBeUndefined()
  })

  test("a new thread clears the questions and starts the next one afresh", () => {
    const cleared = run([...asked, { type: "ended", ended: ANSWERED }, { type: "new-thread" }])
    expect(cleared).toEqual({ exchanges: [], fresh: true })
    expect(run([{ type: "asked", key: KEY, question: QUESTION }], cleared).fresh).toBe(false)
  })
})
