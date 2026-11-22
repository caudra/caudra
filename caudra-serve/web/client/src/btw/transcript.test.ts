import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import type { SessionUpdate } from "@agentclientprotocol/sdk"

import { btwStartedSchema, type BtwEnded } from "@/acp/btw"
import { CATCHUP_QUESTION, EMPTY_THREAD, reduceBtw, TERMINAL_ASKER, UNSEEN_QUESTION, type BtwAction, type BtwThread } from "@/btw/reducer"
import { btwTranscript, type BtwTranscript } from "@/btw/transcript"
import { rowDeriver } from "@/chat/timeline"
import type { AsidePrompt, ChatItem, MessageItem } from "@/chat/types"

const STARTED = btwStartedSchema.parse(
  JSON.parse(readFileSync(new URL("../../../src/chat/fixtures/acp/btw-started.json", import.meta.url), "utf8"))
)
const FIRST = "first"
const SECOND = "second"
const FIRST_ASIDE = "1"
const SECOND_ASIDE = "2"
const QUESTION = "what does the retry loop back off to?"
const FOLLOWUP = "and where does it stop?"
const NAMED_CATCHUP = `${CATCHUP_QUESTION}: the tests`
const FIRST_REPLY = "Thirty seconds."
const SECOND_REPLY = "At five minutes."
const FAILURE = "the provider is unavailable"
const TASK = "task-1"
/** The id both answers give their reply and their call, as separate runs do. */
const REPEATED_ID = "reply"

function run(actions: readonly BtwAction[], thread: BtwThread = EMPTY_THREAD): BtwThread {
  return actions.reduce(reduceBtw, thread)
}

const asked = (key: string, asideId: string, question: string): BtwAction[] => [
  { type: "asked", key, question },
  { type: "accepted", key, asideId },
]
const said = (asideId: string, update: SessionUpdate): BtwAction => ({
  type: "update",
  update: { sessionId: STARTED.sessionId, asideId, type: "session", update },
})
const reply = (asideId: string, text: string) =>
  said(asideId, { sessionUpdate: "agent_message_chunk", messageId: REPEATED_ID, content: { type: "text", text } })
const read = (asideId: string) =>
  said(asideId, { sessionUpdate: "tool_call", toolCallId: REPEATED_ID, title: "src/retry.rs", status: "in_progress" })
const ended = (asideId: string, outcome: BtwEnded["outcome"], fields: Partial<BtwEnded> = {}): BtwAction => ({
  type: "ended",
  ended: { sessionId: STARTED.sessionId, asideId, outcome, ...fields },
})

function textOf(item: ChatItem | undefined): string {
  return item?.type === "message" || item?.type === "notice" ? item.text : item?.type ?? ""
}

/** Each row the transcript shows, as its kind and what it says. */
function shown(transcript: BtwTranscript): [string, string][] {
  return rowDeriver()(transcript).map((row) => [row.kind, row.kind === "work-group" ? row.ids.join() : textOf(transcript.entities[row.id])])
}

const answeredTwice = run([
  ...asked(FIRST, FIRST_ASIDE, QUESTION), read(FIRST_ASIDE), reply(FIRST_ASIDE, FIRST_REPLY), ended(FIRST_ASIDE, "answered"),
  ...asked(SECOND, SECOND_ASIDE, FOLLOWUP), read(SECOND_ASIDE), reply(SECOND_ASIDE, SECOND_REPLY),
])

describe("a side thread as one conversation", () => {
  test("each question starts its answer's turn, and answers that repeat ids stay apart", () => {
    const transcript = btwTranscript(answeredTwice)
    expect(shown(transcript)).toEqual([
      ["prompt", QUESTION], ["tool", "tool"], ["reply", FIRST_REPLY],
      ["prompt", FOLLOWUP], ["tool", "tool"], ["reply", SECOND_REPLY],
    ])
    expect(transcript.turns.order).toHaveLength(2)
    expect(Object.entries(transcript.entities).every(([key, item]) => item.key === key)).toBe(true)
    expect(Object.entries(transcript.turns.owner).every(([key, turn]) => transcript.turns.byId[turn].items.includes(key) || transcript.turns.byId[turn].prompt === key)).toBe(true)
    expect(transcript.openCalls).toHaveLength(1)
    expect(transcript.entities[transcript.openCalls[0]]).toMatchObject({ type: "tool", id: REPEATED_ID })
  })

  test("a chunk into the last answer keeps every earlier exchange as it was", () => {
    const before = btwTranscript(answeredTwice)
    const after = btwTranscript(run([reply(SECOND_ASIDE, " Then it gives up.")], answeredTwice), before)
    const [first, second] = before.parts
    expect(after.parts[0]).toBe(first)
    expect(after.parts[1].prompt).toBe(second.prompt)
    for (const key of Object.keys(first.entities)) expect(after.entities[key]).toBe(before.entities[key])
    for (const turn of first.turns) expect(after.turns.byId[turn.id]).toBe(turn)
    expect(after.revision).toBeGreaterThan(before.revision)
    expect(shown(after).at(-1)).toEqual(["reply", `${SECOND_REPLY} Then it gives up.`])
  })

  test("an unchanged thread gives back the same transcript", () => {
    const transcript = btwTranscript(answeredTwice)
    expect(btwTranscript(answeredTwice, transcript)).toBe(transcript)
  })

  test.each<[string, BtwAction[], string, AsidePrompt, boolean]>([
    ["asked here", asked(FIRST, FIRST_ASIDE, QUESTION), QUESTION, { outcome: "pending" }, true],
    ["asked elsewhere", [{ type: "started", started: STARTED }], STARTED.question, { outcome: "pending", from: STARTED.controller!.label }, false],
    ["heard only after it started", [read(FIRST_ASIDE)], UNSEEN_QUESTION, { outcome: "pending", from: TERMINAL_ASKER, unseen: true }, false],
    ["asked as a catch-up the server has not named", [{ type: "asked", key: FIRST, question: "", catchUp: true }], CATCHUP_QUESTION, { outcome: "pending" }, true],
    ["asked as a catch-up the server named", [
      { type: "asked", key: FIRST, question: "", catchUp: true },
      { type: "accepted", key: FIRST, asideId: STARTED.asideId },
      { type: "started", started: { ...STARTED, question: NAMED_CATCHUP } },
    ], NAMED_CATCHUP, { outcome: "pending" }, true],
    ["refused while asking about a task's form", [
      { type: "asked", key: FIRST, question: QUESTION, taskId: TASK, clarifying: true },
      { type: "refused", key: FIRST, error: FAILURE },
    ], QUESTION, { outcome: "failed", taskId: TASK, clarifying: true }, true],
  ])("a question %s shows as its prompt", (_, actions, text, aside, here) => {
    const { key: _key, ...prompt } = btwTranscript(run(actions)).parts[0].prompt
    expect(prompt).toEqual({ type: "message", role: "user", text, aside, ...(here && { local: "accepted" }) } satisfies Omit<MessageItem, "key">)
  })

  test.each<[string, number, boolean]>([
    ["the same side conversation", STARTED.threadId!, false],
    ["a side conversation started over", STARTED.threadId! + 1, true],
  ])("a question in %s breaks the thread only where it starts over", (_, threadId, parted) => {
    const transcript = btwTranscript(run([
      { type: "started", started: STARTED },
      { type: "started", started: { ...STARTED, asideId: SECOND_ASIDE, threadId } },
    ]))
    expect(transcript.parts.map((part) => part.prompt.aside?.threadBreak ?? false)).toEqual([false, parted])
  })

  test("steps that arrive before the ask is accepted join its one prompt", () => {
    const transcript = btwTranscript(run([
      { type: "asked", key: FIRST, question: QUESTION },
      reply(FIRST_ASIDE, FIRST_REPLY),
      { type: "accepted", key: FIRST, asideId: FIRST_ASIDE },
    ]))
    expect(shown(transcript)).toEqual([["prompt", QUESTION], ["reply", FIRST_REPLY]])
  })

  test.each<[string, BtwAction[], BtwEnded["outcome"], [string, string][]]>([
    ["a late answer fills in the reply", [ended(FIRST_ASIDE, "answered", { answer: FIRST_REPLY })], "answered", [["prompt", QUESTION], ["reply", FIRST_REPLY]]],
    ["a failed answer ends on its error", [reply(FIRST_ASIDE, FIRST_REPLY), ended(FIRST_ASIDE, "failed", { error: FAILURE })], "failed", [["prompt", QUESTION], ["reply", FIRST_REPLY], ["notice", FAILURE]]],
  ])("%s", (_, actions, outcome, rows) => {
    const transcript = btwTranscript(run([...asked(FIRST, FIRST_ASIDE, QUESTION), ...actions]))
    expect(shown(transcript)).toEqual(rows)
    expect(transcript.parts[0].prompt.aside?.outcome).toBe(outcome)
  })

  test("a new thread empties the conversation", () => {
    const before = btwTranscript(answeredTwice)
    const after = btwTranscript(reduceBtw(answeredTwice, { type: "new-thread" }), before)
    expect(after.parts).toEqual([])
    expect(after.entities).toEqual({})
    expect(after.turns.order).toEqual([])
  })
})
