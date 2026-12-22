import type { SessionUpdate } from "@agentclientprotocol/sdk"
import { describe, expect, test } from "bun:test"

import type { StructuredEvent } from "@/acp/structured"
import { turnFacts } from "@/chat/turn/facts"
import { transcriptKeys } from "@/chat/turns"
import type { ChatEvent, ChatItem } from "@/chat/types"
import type { TranscriptPage } from "@/orchestration/model"
import { MAX_HAVE_ID_BYTES, MAX_HAVE_IDS } from "@/sessions/meta"
import {
  applyEarlier,
  applyEnd,
  applyLive,
  applyPage,
  applyReadFailed,
  applySave,
  earlierThan,
  newConversation,
  nextRead,
  startRead,
  unplaced,
  type ChildConversation,
  type PageRead,
} from "./reconcile"
import { NOT_SAVED_TEXT } from "./words"

const CHILD = "child"
const CHILD_SESSION = `parent/${CHILD}`
const INVOCATION = "invocation-1"
const NEWER_INVOCATION = "invocation-2"
const SNAPSHOT = "snapshot-1"
const PAGE = 50
const SEEDS = 300
const PROMPTED_AT = 10_000
const GUIDED_AT = 14_000
const ENDED_AT = 19_000
const THOUGHT_MS = 1_200
const USAGE = { input_tokens: 120, output_tokens: 40, cache_creation_input_tokens: 0, cache_read_input_tokens: 0 }
const SAVED_TURN_MS = 7_300
const MODEL = "model"
const PROVIDER = "provider"
const CALL_ID = "call-read"
const NESTED_ID = `${CALL_ID}:0`
const BATCH_TOOL = "batch"
const PRINTED = "compiling caudra\n"
const PRINTED_LINES = 40
const BATCH_OUTPUT = { Batch: { entries: [{ tool: "shell", effect: "mutating", summary: "cargo build", status: "Success" }], text: "" } }
const LIVE_OUTPUT = { Plain: { text: "live" } }
const SAVED_OUTPUT = { Plain: { text: "saved" } }
const CHECKED = { type: "decision", feature: "shell_effect", anchor: { tool: CALL_ID }, mode: "enforce", outcome: "acted", summary: "Read only", details: [] } as const satisfies StructuredEvent
const RECALLED = { type: "decision", feature: "memory_recall", anchor: { history: 2 }, mode: "enforce", outcome: "acted", summary: "Recalled a memory", details: [] } as const satisfies StructuredEvent
const ADVISED = { ...CHECKED, feature: "permission_advisory", summary: "Looks safe to run" } as const satisfies StructuredEvent
const NOTED = { ...CHECKED, feature: "tool_screening", summary: "Screened the command" } as const satisfies StructuredEvent
const RESUMED = { type: "injected", text: "<system-reminder>\n# Resumed after interruption\n</system-reminder>", message_id: "reminder-1" } as const satisfies StructuredEvent
const RESUMED_KEY = `injected:${RESUMED.message_id}`

type Part = { kind: "user" | "agent" | "thought"; id: string; chunks: string[] } | { kind: "call"; id: string; owner: string } | { kind: "result"; id: string }

/** One message of the child's history as the server holds it: what streams live, and what a page shows. */
interface Message {
  index: number
  part: Part
  /** Never saved: its stream was reset. */
  reset?: true
}

function chunk(kind: "user" | "agent" | "thought", messageId: string, text: string, index?: number): SessionUpdate {
  const sessionUpdate = kind === "user" ? "user_message_chunk" : kind === "agent" ? "agent_message_chunk" : "agent_thought_chunk"
  return { sessionUpdate, messageId, content: { type: "text", text }, ...(index === undefined ? {} : { _meta: { caudra: { messageIndex: index } } }) } as SessionUpdate
}

function call(id: string, owner: string, index?: number): SessionUpdate {
  return { sessionUpdate: "tool_call", toolCallId: id, title: id, _meta: { caudra: { toolName: "shell", messageId: owner, ...(index === undefined ? {} : { messageIndex: index }) } } }
}

function result(id: string, index?: number): SessionUpdate {
  return { sessionUpdate: "tool_call_update", toolCallId: id, status: "completed", _meta: { caudra: { toolName: "shell", ...(index === undefined ? {} : { messageIndex: index }) } } }
}

/** `value` with the structured output `output`, as a call's end carries it. */
function withOutput(value: SessionUpdate, output: object): SessionUpdate {
  const meta = (value._meta ?? {}) as { caudra?: object }
  return { ...value, _meta: { ...meta, caudra: { ...meta.caudra, output } } } as SessionUpdate
}

function liveFrames(message: Message): SessionUpdate[] {
  const { part } = message
  if (part.kind === "call") return [call(part.id, part.owner)]
  if (part.kind === "result") return [result(part.id)]
  return part.chunks.map((text) => chunk(part.kind as "user", part.id, text))
}

function pageUpdates(message: Message): SessionUpdate[] {
  const { part, index } = message
  if (part.kind === "call") return [call(part.id, part.owner, index)]
  if (part.kind === "result") return [result(part.id, index)]
  return [chunk(part.kind as "user", part.id, part.chunks.join(""), index)]
}

function structured(event: StructuredEvent, eventId?: string): ChatEvent {
  return { type: "structured", notification: { sessionId: CHILD_SESSION, runId: null, ...(eventId === undefined ? {} : { eventId }), event } }
}

function update(value: SessionUpdate): ChatEvent {
  return { type: "update", update: value }
}

/** `value` hosting `decisions`, as a saved page puts them on it. */
function hostingDecisions(value: SessionUpdate, ...decisions: StructuredEvent[]): SessionUpdate {
  const meta = (value._meta ?? {}) as { caudra?: object }
  return { ...value, _meta: { ...meta, caudra: { ...meta.caudra, decisions } } } as SessionUpdate
}

/** `page` holding `event`, which the message at `messageIndex` told. */
function holding(page: TranscriptPage, event: StructuredEvent, messageIndex: number): TranscriptPage {
  return { ...page, notices: [...(page.notices ?? []), { eventId: `history:${messageIndex}`, event, messageIndex }] }
}

/** `value` carrying the totals of the turn it ends, as a saved page puts them on it. */
function carrying<Update extends Record<string, unknown>>(value: Update, totals: StructuredEvent): Update {
  const meta = (value._meta ?? {}) as { caudra?: object }
  return { ...value, _meta: { ...meta, caudra: { ...meta.caudra, turnTotals: totals } } }
}

const PROMPT: Message = { index: 0, part: { kind: "user", id: "prompt", chunks: ["List every caller."] } }
const THINKING: Message = { index: 1, part: { kind: "thought", id: "first:thought:0", chunks: ["Look", "ing."] } }
const FIRST: Message = { index: 1, part: { kind: "agent", id: "first", chunks: ["First ", "answer."] } }
const CALL: Message = { index: 2, part: { kind: "call", id: "call-read", owner: "asking" } }
const RESULT: Message = { index: 3, part: { kind: "result", id: "call-read" } }
const GUIDANCE: Message = { index: 4, part: { kind: "user", id: "guidance", chunks: ["Check the assumption."] } }
const LAST: Message = { index: 5, part: { kind: "agent", id: "last", chunks: ["Checked", " it."] } }
const RESET: Message = { index: 5, part: { kind: "agent", id: "cut-off", chunks: ["Half"] }, reset: true }

const HISTORY = [PROMPT, THINKING, FIRST, CALL, RESULT, GUIDANCE, LAST]
const EXPECTED_KEYS = ["user:prompt", "thought:first:thought:0", "agent:first", "tool:call-read", "user:guidance", "agent:last"]

/** The server: which messages a snapshot holds once `saved` of them are saved, and the page a read gets. */
function answer(history: readonly Message[], saved: number, finished: boolean, read: PageRead): TranscriptPage {
  const kept = history.filter((message) => !message.reset)
  const indexes = [...new Set(kept.map((message) => message.index))].slice(0, saved)
  const total = indexes.length === 0 ? 0 : indexes.at(-1)! + 1
  const start = read.position === "end" ? Math.max(0, Math.floor((total - 1) / PAGE) * PAGE) : read.position
  const end = Math.min(total, start + PAGE)
  const inSnapshot = kept.filter((message) => indexes.includes(message.index))
  const ids = new Set(inSnapshot.flatMap(({ part }) => (part.kind === "call" ? [part.id, part.owner] : [part.id.split(":thought:")[0]])))
  const settled = new Set(inSnapshot.flatMap(({ part }) => (part.kind === "result" ? [part.id] : [])))
  return {
    taskId: CHILD,
    invocationId: INVOCATION,
    updates: inSnapshot.filter((message) => message.index >= start && message.index < end).flatMap(pageUpdates),
    nextCursor: end < total ? end : null,
    prevCursor: start === 0 ? null : start - PAGE,
    total,
    snapshotId: total === 0 ? null : SNAPSHOT,
    snapshotChanged: false,
    stableIds: true,
    start,
    end,
    saved: read.have.filter((id) => ids.has(id)),
    settled: read.have.filter((id) => settled.has(id)),
    finished,
    dropped: false,
  }
}

function seeded(seed: number): () => number {
  let state = seed
  return () => {
    state = (state * 1103515245 + 12345) & 0x7fffffff
    return state / 0x7fffffff
  }
}

interface Arrival {
  at: number
  apply: (conversation: ChildConversation) => ChildConversation
}

/** Runs one interleaving: the child's messages stream and are saved one by
 * one, this page attaches at message `gate`, and each read is answered after
 * a delay the seed picks, from what the server holds then. */
function simulate(history: readonly Message[], seed: number): ChildConversation {
  const random = seeded(seed)
  const indexes = [...new Set(history.map((message) => message.index))]
  const gate = Math.floor(random() * indexes.length)
  const queue: Arrival[] = []
  let savedCount = 0
  let step = 0
  let finished = false
  const savedAt: number[] = []
  history.forEach((message, position) => {
    const at = position * 2
    if (indexes.indexOf(message.index) >= gate) {
      for (const frame of liveFrames(message)) queue.push({ at, apply: (conversation) => applyLive(conversation, update(frame), null) })
      if (message.reset) queue.push({ at, apply: (conversation) => applyLive(conversation, structured({ type: "stream_reset", messageId: message.part.id }), null) })
    }
    const last = history[position + 1]?.index !== message.index
    if (last && !message.reset) savedAt.push(at + 1)
  })
  savedAt.forEach((at, count) => {
    queue.push({
      at,
      apply: (conversation) => {
        savedCount = count + 1
        return applySave(conversation, { type: "task_transcript_saved", taskId: CHILD, invocationId: INVOCATION, messages: savedCount, snapshotId: SNAPSHOT, rewritten: false })
      },
    })
  })
  const endAt = history.length * 2 + 1
  queue.push({ at: endAt, apply: (conversation) => ((finished = true), applyEnd(conversation, null)) })
  let conversation = newConversation(CHILD, CHILD_SESSION, "parent-call", gate > 0)
  while (queue.length > 0) {
    queue.sort((a, b) => a.at - b.at)
    const next = queue.shift()!
    step = next.at
    conversation = next.apply(conversation)
    const read = nextRead(conversation)
    if (read === null) continue
    conversation = startRead(conversation, read)
    const delay = Math.floor(random() * 4)
    queue.push({ at: step + delay + 0.5, apply: (held) => applyPage(held, read, answer(history, savedCount, finished, read)) })
  }
  return conversation
}

function shownKeys(conversation: ChildConversation): string[] {
  return transcriptKeys(conversation.shown.turns)
}

function textOf(item: ChatItem | undefined): string | undefined {
  return item?.type === "message" || item?.type === "notice" ? item.text : undefined
}

describe("a child's conversation from live frames and saved pages", () => {
  test("every interleaving of live frames, saves and late reads draws each item once, in saved order", () => {
    for (let seed = 1; seed <= SEEDS; seed++) {
      const conversation = simulate(HISTORY, seed)
      const keys = shownKeys(conversation).filter((key) => !key.startsWith("usage:"))
      expect({ seed, keys }).toEqual({ seed, keys: EXPECTED_KEYS })
      expect(textOf(conversation.shown.entities["agent:last"])).toBe("Checked it.")
      const read = conversation.shown.entities["tool:call-read"]
      expect(read?.type === "tool" && read.call.execution).toBe("succeeded")
    }
  })

  test("a message whose stream was reset is never drawn, however the reads fall", () => {
    const history = [PROMPT, FIRST, RESET, { ...LAST, index: 6 }]
    for (let seed = 1; seed <= SEEDS; seed++) {
      const keys = shownKeys(simulate(history, seed))
      expect({ seed, reset: keys.includes("agent:cut-off"), last: keys.at(-1) }).toEqual({ seed, reset: false, last: "agent:last" })
    }
  })

  test("live before the page and the page before live end the same, for any saved history and any live tail of it", () => {
    for (let seed = 1; seed <= SEEDS; seed++) {
      const random = seeded(seed)
      const saved = HISTORY.slice(0, 1 + Math.floor(random() * HISTORY.length))
      const savedCount = new Set(saved.map((message) => message.index)).size
      const frames = saved.slice(Math.floor(random() * saved.length)).flatMap(liveFrames).map(update)
      let liveFirst = newConversation(CHILD, CHILD_SESSION, null, true)
      for (const frame of frames) liveFirst = applyLive(liveFirst, frame, null)
      const asked = nextRead(liveFirst)!
      liveFirst = applyPage(startRead(liveFirst, asked), asked, answer(saved, savedCount, false, asked))
      const read: PageRead = { position: "end", have: [] }
      let pageFirst = applyPage(startRead(newConversation(CHILD, CHILD_SESSION, null, true), read), read, answer(saved, savedCount, false, read))
      for (const frame of frames) pageFirst = applyLive(pageFirst, frame, null)
      expect({ seed, keys: shownKeys(pageFirst) }).toEqual({ seed, keys: shownKeys(liveFirst) })
      expect({ seed, entities: pageFirst.shown.entities }).toEqual({ seed, entities: liveFirst.shown.entities })
    }
  })

  test("a page answered twice shows what it showed once", () => {
    for (let seed = 1; seed <= SEEDS; seed++) {
      const random = seeded(seed)
      const savedCount = 1 + Math.floor(random() * new Set(HISTORY.map((message) => message.index)).size)
      let conversation = newConversation(CHILD, CHILD_SESSION, null, true)
      for (const frame of HISTORY.slice(Math.floor(random() * HISTORY.length)).flatMap(liveFrames)) conversation = applyLive(conversation, update(frame), null)
      const read = nextRead(conversation)!
      const page = answer(HISTORY, savedCount, random() < 0.5, read)
      const once = applyPage(startRead(conversation, read), read, page)
      const twice = applyPage(startRead(once, read), read, page)
      expect({ seed, keys: shownKeys(twice) }).toEqual({ seed, keys: shownKeys(once) })
      expect({ seed, entities: twice.shown.entities }).toEqual({ seed, entities: once.shown.entities })
    }
  })

  test("a live item the page omits but the snapshot saved waits for its own page", () => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, true)
    for (const frame of liveFrames(LAST)) conversation = applyLive(conversation, update(frame), null)
    const read = nextRead(conversation)!
    expect(read.have).toEqual(["last"])
    conversation = applyPage(startRead(conversation, read), read, {
      ...answer([PROMPT], 1, false, read),
      updates: [chunk("agent", "later", "Later.", 60)],
      start: 50,
      end: 62,
      total: 62,
      prevCursor: 0,
      saved: ["last"],
    })
    expect(shownKeys(conversation)).toEqual(["agent:later"])
    expect(earlierThan(conversation)).toBe(50)
  })

  test("a stream reset drops the message and its thinking, and its later frames change nothing", () => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, false)
    for (const frame of [...liveFrames(THINKING), ...liveFrames(FIRST)]) conversation = applyLive(conversation, update(frame), null)
    conversation = applyLive(conversation, structured({ type: "stream_reset", messageId: "first" }), null)
    conversation = applyLive(conversation, structured({ type: "stream_reset", messageId: "first" }), null)
    conversation = applyLive(conversation, update(chunk("agent", "first", "late")), null)
    conversation = applyLive(conversation, structured({ type: "stream_reset", messageId: "never-seen" }), null)
    expect(shownKeys(conversation)).toEqual([])
  })

  test("a rewrite mid-stream drops the pages and the live items and reads from the end", () => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, true)
    const read = nextRead(conversation)!
    conversation = applyPage(startRead(conversation, read), read, answer(HISTORY, 3, false, read))
    conversation = applyLive(conversation, update(chunk("agent", "streaming", "Half")), null)
    conversation = applySave(conversation, { type: "task_transcript_saved", taskId: CHILD, invocationId: INVOCATION, messages: 2, snapshotId: "snapshot-2", rewritten: true })
    expect(shownKeys(conversation)).toEqual([])
    expect(nextRead(conversation)).toEqual({ position: "end", have: [] })
    conversation = applyLive(conversation, update(chunk("agent", "streaming", " more")), null)
    expect(conversation.live.entities["agent:streaming"]).toBeUndefined()
  })

  test.each([
    ["keeps its pages when the continuation keeps the snapshot", SNAPSHOT, ["user:prompt", "thought:first:thought:0", "agent:first"]],
    ["reads again when the continuation's ids are new", "snapshot-2", []],
  ])("a continued task %s", (_name, snapshotId, keys) => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, true)
    const read = nextRead(conversation)!
    conversation = applyPage(startRead(conversation, read), read, answer(HISTORY, 2, true, read))
    conversation = applySave(conversation, { type: "task_transcript_saved", taskId: CHILD, invocationId: "invocation-2", messages: 2, snapshotId, rewritten: false })
    expect(shownKeys(conversation)).toEqual(keys)
  })

  test.each([
    ["with nothing live says the conversation was not saved", false, ["notice:not-saved"]],
    ["keeps what streamed live", true, ["user:prompt"]],
  ])("a dropped final transcript %s", (_name, streamed, keys) => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, true)
    const read = nextRead(conversation)!
    conversation = startRead(conversation, read)
    if (streamed) for (const frame of liveFrames(PROMPT)) conversation = applyLive(conversation, update(frame), null)
    conversation = applyPage(conversation, read, { ...answer([], 0, true, read), dropped: true })
    const again = nextRead(conversation)
    if (again !== null) conversation = applyPage(startRead(conversation, again), again, { ...answer([], 0, true, again), dropped: true })
    expect(shownKeys(conversation)).toEqual(keys)
    if (!streamed) expect(textOf(conversation.shown.entities["notice:not-saved"])).toBe(NOT_SAVED_TEXT)
  })

  test.each([
    ["with nothing live says the conversation was not saved", false, ["notice:not-saved"]],
    ["keeps what streamed live", true, ["user:prompt"]],
  ])("a child seen from its start whose tail read says it was dropped %s", (_name, streamed, keys) => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, false)
    if (streamed) for (const frame of liveFrames(PROMPT)) conversation = applyLive(conversation, update(frame), null)
    conversation = applyEnd(conversation, null)
    const read = nextRead(conversation)!
    conversation = applyPage(startRead(conversation, read), read, { ...answer([], 0, true, read), dropped: true })
    expect(nextRead(conversation)).toBeNull()
    expect(shownKeys(conversation)).toEqual(keys)
    if (!streamed) expect(textOf(conversation.shown.entities["notice:not-saved"])).toBe(NOT_SAVED_TEXT)
  })

  test("a late attach draws the next message after the saved ones, without asking", () => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, true)
    const read = nextRead(conversation)!
    conversation = applyPage(startRead(conversation, read), read, answer(HISTORY, 2, false, read))
    for (const frame of liveFrames(GUIDANCE)) conversation = applyLive(conversation, update(frame), null)
    expect(nextRead(conversation)).toBeNull()
    expect(shownKeys(conversation)).toEqual(["user:prompt", "thought:first:thought:0", "agent:first", "user:guidance"])
  })

  test("a call that finished live keeps its end until the saved call settles", () => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, true)
    for (const message of [CALL, RESULT]) for (const frame of liveFrames(message)) conversation = applyLive(conversation, update(frame), null)
    const read = nextRead(conversation)!
    conversation = applyPage(startRead(conversation, read), read, { ...answer([PROMPT, FIRST, CALL], 3, false, read), settled: [] })
    const shown = conversation.shown.entities["tool:call-read"]
    expect(shown?.type === "tool" && shown.call.execution).toBe("succeeded")
  })

  test("a call still open on an unsettled page keeps where it stands live", () => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, true)
    for (const frame of liveFrames(CALL)) conversation = applyLive(conversation, update(frame), null)
    conversation = applyLive(conversation, update({ sessionUpdate: "tool_call_update", toolCallId: "call-read", _meta: { caudra: { stage: "awaitingApproval" } } }), null)
    const read = nextRead(conversation)!
    conversation = applyPage(startRead(conversation, read), read, { ...answer([PROMPT, FIRST, CALL], 3, false, read), settled: [] })
    const shown = conversation.shown.entities["tool:call-read"]
    expect(shown?.type === "tool" && shown.call.execution).toBe("awaitingApproval")
  })

  test("a saved creation never overwrites a call that finished live, even once the page settles it", () => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, true)
    for (const message of [CALL, RESULT]) for (const frame of liveFrames(message)) conversation = applyLive(conversation, update(frame), null)
    const read = nextRead(conversation)!
    conversation = applyPage(startRead(conversation, read), read, { ...answer([PROMPT, FIRST, CALL], 3, false, read), settled: ["call-read"] })
    const shown = conversation.shown.entities["tool:call-read"]
    expect(shown?.type === "tool" && shown.call.execution).toBe("succeeded")
  })

  test("a saved result settles a call still open live", () => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, true)
    for (const frame of liveFrames(CALL)) conversation = applyLive(conversation, update(frame), null)
    const read = nextRead(conversation)!
    conversation = applyPage(startRead(conversation, read), read, { ...answer([PROMPT, FIRST, CALL, RESULT], 4, false, read), settled: ["call-read"] })
    const shown = conversation.shown.entities["tool:call-read"]
    expect(shown?.type === "tool" && shown.call.execution).toBe("succeeded")
  })

  /** The batch `CALL_ID` after `frames` streamed live and a page saved its end, and the conversation that shows it. */
  function savedBatch(frames: readonly ChatEvent[]) {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, true)
    for (const frame of [update({ ...call(CALL_ID, "asking"), _meta: { caudra: { toolName: BATCH_TOOL, messageId: "asking" } } }), ...frames]) conversation = applyLive(conversation, frame, null)
    const read = nextRead(conversation)!
    conversation = applyPage(startRead(conversation, read), read, { ...answer([PROMPT, FIRST, CALL, RESULT], 4, false, read), settled: [CALL_ID] })
    const shown = conversation.shown.entities[`tool:${CALL_ID}`]
    if (shown?.type !== "tool") throw new Error(`no row for ${CALL_ID}`)
    return { conversation, shown }
  }
  const printed = (toolCallId: string) => structured({ type: "shellOutput", toolCallId, tail: PRINTED, bytes: PRINTED.length })

  test("a finished saved call keeps the output its live copy ended with and the decisions made on it, never what it printed", () => {
    const { conversation, shown } = savedBatch([printed(CALL_ID), printed(NESTED_ID), structured(CHECKED), update(withOutput({ ...result(CALL_ID), _meta: { caudra: { toolName: BATCH_TOOL } } }, BATCH_OUTPUT))])

    expect(shown.call.execution).toBe("succeeded")
    expect(shown.call.structured?.output).toMatchObject(BATCH_OUTPUT)
    expect(shown.decisions).toMatchObject([{ subject: CALL_ID, summary: CHECKED.summary }])
    expect([shown.call.tail, shown.call.childTails]).toEqual([undefined, undefined])
    expect(applyLive(conversation, update(chunk("agent", "later", "Later.")), null).shown.entities[shown.key]).toBe(shown)
  })

  test("a finished saved call shows none of the progress of a live copy that still runs", () => {
    const running = structured({ type: "batch_progress", id: CALL_ID, index: 0, entry: { tool: "shell", effect: "mutating", summary: "cargo build", status: "Running" } })
    const { shown } = savedBatch([running, printed(CALL_ID), printed(NESTED_ID)])

    expect(shown.call.execution).toBe("succeeded")
    expect([shown.call.structured?.output, shown.call.tail, shown.call.childTails]).toEqual([undefined, undefined, undefined])
  })

  test("a running saved call keeps what its live copy printed and how many lines that was", () => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, true)
    const counted = (toolCallId: string) => structured({ type: "shellOutput", toolCallId, tail: PRINTED, bytes: PRINTED.length, lines: PRINTED_LINES })
    for (const frame of [update({ ...call(CALL_ID, "asking"), _meta: { caudra: { toolName: BATCH_TOOL, messageId: "asking" } } }), counted(CALL_ID), counted(NESTED_ID)]) {
      conversation = applyLive(conversation, frame, null)
    }
    const read = nextRead(conversation)!
    conversation = applyPage(startRead(conversation, read), read, answer([PROMPT, FIRST, CALL], 3, false, read))
    const shown = conversation.shown.entities[`tool:${CALL_ID}`]
    if (shown?.type !== "tool") throw new Error(`no row for ${CALL_ID}`)

    expect([shown.call.tail, shown.call.printedLines]).toEqual([PRINTED, PRINTED_LINES])
    expect([shown.call.childTails?.[NESTED_ID], shown.call.childLines?.[NESTED_ID]]).toEqual([PRINTED, PRINTED_LINES])
  })

  test("a finished saved call settles the decisions its live copy still waited on", () => {
    const { shown } = savedBatch([structured(CHECKED), structured({ type: "decision_pending", feature: "recall", anchor: { tool: CALL_ID } })])

    expect(shown.decisions?.map(({ state }) => state)).toEqual(["settled"])
  })

  test.each([
    ["a saved end", [PROMPT, FIRST, CALL, RESULT], [CALL_ID]],
    ["a live end its page has yet to save", [PROMPT, FIRST, CALL], []],
  ] as const)("after %s, a call shows each verdict its saved and live copies hold once, and none still pending", (_, history, settled) => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, true)
    const pending = structured({ type: "decision_pending", feature: RECALLED.feature, anchor: { tool: CALL_ID } })
    for (const frame of [update(call(CALL_ID, "asking")), structured(ADVISED), structured(NOTED), pending, update(result(CALL_ID))]) conversation = applyLive(conversation, frame, null)
    const read = nextRead(conversation)!
    const page = answer(history, history.length, false, read)
    const updates = page.updates.map((value) => (value.sessionUpdate === "tool_call" ? hostingDecisions(value as SessionUpdate, CHECKED, ADVISED) : value))
    conversation = applyPage(startRead(conversation, read), read, { ...page, updates, settled: [...settled] })

    const shown = conversation.shown.entities[`tool:${CALL_ID}`]
    expect(shown?.decisions?.map((decision) => decision.state === "settled" && decision.summary)).toEqual([CHECKED.summary, ADVISED.summary, NOTED.summary])
  })

  test("a finished saved call that holds its own output keeps it over its live copy's", () => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, true)
    for (const frame of [call(CALL_ID, "asking"), withOutput(result(CALL_ID), LIVE_OUTPUT)]) conversation = applyLive(conversation, update(frame), null)
    const read = nextRead(conversation)!
    const page = answer([PROMPT, FIRST, CALL, RESULT], 4, false, read)
    const updates = page.updates.map((saved) => (saved.sessionUpdate === "tool_call_update" ? withOutput(saved as SessionUpdate, SAVED_OUTPUT) : saved))
    conversation = applyPage(startRead(conversation, read), read, { ...page, updates, settled: [CALL_ID] })
    const shown = conversation.shown.entities[`tool:${CALL_ID}`]

    expect(shown?.type === "tool" && shown.call.structured?.output).toMatchObject(SAVED_OUTPUT)
  })

  test("a live item that arrives while a read is out waits for a page to place it", () => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, true)
    const read = nextRead(conversation)!
    conversation = applyPage(startRead(conversation, read), read, answer(HISTORY, 2, false, read))
    conversation = applySave(conversation, { type: "task_transcript_saved", taskId: CHILD, invocationId: INVOCATION, messages: 3, snapshotId: SNAPSHOT, rewritten: false })
    const out = nextRead(conversation)!
    conversation = startRead(conversation, out)
    for (const frame of liveFrames(GUIDANCE)) conversation = applyLive(conversation, update(frame), null)
    expect(shownKeys(conversation)).not.toContain("user:guidance")
    conversation = applyPage(conversation, out, answer(HISTORY, 3, false, out))
    const placing = nextRead(conversation)!
    expect(placing.have).toEqual(["guidance"])
    conversation = applyPage(startRead(conversation, placing), placing, answer(HISTORY, 3, false, placing))
    expect(shownKeys(conversation).at(-1)).toBe("user:guidance")
  })

  test("a page from another snapshot drops what was held and reads from the end", () => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, true)
    const read = nextRead(conversation)!
    conversation = applyPage(startRead(conversation, read), read, answer(HISTORY, 3, false, read))
    conversation = applySave(conversation, { type: "task_transcript_saved", taskId: CHILD, invocationId: INVOCATION, messages: 4, snapshotId: SNAPSHOT, rewritten: false })
    const again = nextRead(conversation)!
    conversation = applyPage(startRead(conversation, again), again, { ...answer(HISTORY, 4, false, again), snapshotId: "snapshot-2" })
    expect(shownKeys(conversation)).toEqual([])
    expect(nextRead(conversation)).toEqual({ position: "end", have: [] })
  })

  test("a past run reads its own invocation, and a page of another run changes nothing", () => {
    const run = { taskId: CHILD, invocationId: INVOCATION }
    let conversation = newConversation(CHILD, null, null, true, run)
    const read = nextRead(conversation)!
    expect(read.run).toEqual(run)
    conversation = startRead(conversation, read)
    const stale = applyPage(conversation, read, { ...answer(HISTORY, 3, true, read), invocationId: NEWER_INVOCATION })
    expect(stale).toBe(conversation)
    conversation = applyPage(conversation, read, answer(HISTORY, 3, true, read))
    expect(shownKeys(conversation)).toEqual(EXPECTED_KEYS.slice(0, 4))
  })

  test("a conversation that follows the task takes the page of its newest run", () => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, true)
    const read = nextRead(conversation)!
    expect(read.run).toBeUndefined()
    conversation = applyPage(startRead(conversation, read), read, { ...answer(HISTORY, 3, true, read), invocationId: NEWER_INVOCATION })
    expect(shownKeys(conversation)).toEqual(EXPECTED_KEYS.slice(0, 4))
  })

  test("a live call left out of its saved message is dropped", () => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, true)
    const read = nextRead(conversation)!
    conversation = applyPage(startRead(conversation, read), read, answer(HISTORY, 1, false, read))
    conversation = applyLive(conversation, update(call("abandoned", "asking")), null)
    expect(shownKeys(conversation)).toContain("tool:abandoned")
    conversation = applySave(conversation, { type: "task_transcript_saved", taskId: CHILD, invocationId: INVOCATION, messages: 3, snapshotId: SNAPSHOT, rewritten: false })
    const again = nextRead(conversation)!
    expect(again.have).toEqual(["asking"])
    conversation = applyPage(startRead(conversation, again), again, { ...answer(HISTORY, 3, false, again), saved: ["asking"] })
    expect(shownKeys(conversation)).not.toContain("tool:abandoned")
  })

  test("ids saved without kept identities show the pages alone", () => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, true)
    const read = nextRead(conversation)!
    conversation = applyPage(startRead(conversation, read), read, { ...answer(HISTORY, 2, false, read), stableIds: false })
    conversation = applyLive(conversation, update(chunk("agent", "live", "Live.")), null)
    expect(shownKeys(conversation)).not.toContain("agent:live")
    conversation = applySave(conversation, { type: "task_transcript_saved", taskId: CHILD, invocationId: INVOCATION, messages: 2, snapshotId: SNAPSHOT, rewritten: false })
    expect(nextRead(conversation)?.have).toEqual([])
  })

  test("an injected notice is drawn after the item it followed, and outlives the live copy of it", () => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, true)
    const read = nextRead(conversation)!
    conversation = startRead(conversation, read)
    for (const frame of liveFrames(PROMPT)) conversation = applyLive(conversation, update(frame), null)
    conversation = applyLive(conversation, structured({ type: "injected", text: "Environment" }, "event-1"), null)
    conversation = applyLive(conversation, structured({ type: "injected", text: "Environment" }, "event-1"), null)
    conversation = applyPage(conversation, read, answer(HISTORY, 2, true, read))
    expect(shownKeys(conversation).slice(0, 2)).toEqual(["user:prompt", "injected:event-1"])
    expect(shownKeys(conversation).filter((key) => key === "injected:event-1")).toHaveLength(1)
  })

  const ASKED = chunk("user", "prompt", "List every caller.", 0)
  const ANSWERED = chunk("agent", "first", "First answer.", 2)
  const told = (updates: SessionUpdate[]) => (read: PageRead) => holding({ ...answer(HISTORY, 2, true, read), updates }, RESUMED, 1)

  test.each([
    ["after the item before the message it tells", [ASKED, ANSWERED], ["user:prompt", RESUMED_KEY, "agent:first"]],
    ["first, where no item comes before it", [ANSWERED], [RESUMED_KEY, "agent:first"]],
    ["alone, on a page of nothing but notices", [], [RESUMED_KEY]],
  ])("a reloaded child draws a notice its page holds %s", (_, updates, keys) => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, true)
    const read = nextRead(conversation)!
    conversation = applyPage(startRead(conversation, read), read, told(updates)(read))
    expect(shownKeys(conversation)).toEqual(keys)
    expect(textOf(conversation.shown.entities[RESUMED_KEY])).toBe(RESUMED.text)
  })

  test("a notice told live and held on a page is drawn once, where the page puts it", () => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, true)
    const read = nextRead(conversation)!
    conversation = startRead(conversation, read)
    conversation = applyLive(conversation, structured(RESUMED, "event-1"), null)
    for (const frame of liveFrames(PROMPT)) conversation = applyLive(conversation, update(frame), null)
    conversation = applyPage(conversation, read, told([ASKED, ANSWERED])(read))
    expect(shownKeys(conversation)).toEqual(["user:prompt", RESUMED_KEY, "agent:first"])
  })

  test.each([
    ["restated under the message it was told in", RESUMED.message_id],
    ["kept in the tail under a message the rewrite gave it", "reminder-2"],
  ])("a notice told live, then %s by a compaction, is drawn once", (_, kept) => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, true)
    const read = nextRead(conversation)!
    conversation = applyPage(startRead(conversation, read), read, answer(HISTORY, 1, false, read))
    conversation = applyLive(conversation, structured(RESUMED, "event-1"), null)
    conversation = applySave(conversation, { type: "task_transcript_saved", taskId: CHILD, invocationId: INVOCATION, messages: 2, snapshotId: "snapshot-2", rewritten: true })
    expect(shownKeys(conversation)).toEqual([RESUMED_KEY])
    const again = nextRead(conversation)!
    conversation = applyPage(startRead(conversation, again), again, holding({ ...answer(HISTORY, 1, false, again), updates: [ASKED] }, { ...RESUMED, message_id: kept }, 1))
    expect(shownKeys(conversation)).toEqual(["user:prompt", `injected:${kept}`])
  })

  test("a notice told live after a load follows what the load showed", () => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, true)
    const read = nextRead(conversation)!
    conversation = applyPage(startRead(conversation, read), read, answer(HISTORY, 1, false, read))
    conversation = applyLive(conversation, structured(RESUMED, "event-1"), null)
    for (const frame of liveFrames(FIRST)) conversation = applyLive(conversation, update(frame), null)
    expect(shownKeys(conversation)).toEqual(["user:prompt", RESUMED_KEY, "agent:first"])
  })

  test("a pending call draws before its creation, and the creation joins it", () => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, false)
    conversation = applyLive(conversation, structured({ type: "tool_pending", id: "call-read", name: "shell" }), null)
    const pending = conversation.shown.entities["tool:call-read"]
    expect(pending?.type === "tool" && pending.call.execution).toBe("drafting")
    conversation = applyLive(conversation, update(call("call-read", "asking")), null)
    expect(shownKeys(conversation)).toEqual(["tool:call-read"])
  })

  test("a stream reset drops the calls its message made and the drafts that came after it began", () => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, false)
    for (const frame of liveFrames(FIRST)) conversation = applyLive(conversation, update(frame), null)
    conversation = applyLive(conversation, update(call("owned", "first")), null)
    conversation = applyLive(conversation, structured({ type: "tool_pending", id: "drafted", name: "shell" }), null)
    conversation = applyLive(conversation, structured({ type: "stream_reset", messageId: "first" }), null)
    conversation = applyLive(conversation, update({ sessionUpdate: "tool_call_update", toolCallId: "drafted", status: "failed" }), null)
    expect(shownKeys(conversation)).toEqual([])
  })

  test("a child seen whole live reads its tail once it ends, and drops what it never saved", () => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, false)
    for (const frame of [...liveFrames(PROMPT), ...liveFrames(FIRST)]) conversation = applyLive(conversation, update(frame), null)
    conversation = applyLive(conversation, update(call("abandoned", "first")), null)
    expect(nextRead(conversation)).toBeNull()
    conversation = applyEnd(conversation, null)
    const read = nextRead(conversation)!
    expect(read.have).toEqual(["prompt", "first", "abandoned"])
    conversation = applyPage(startRead(conversation, read), read, answer([PROMPT, FIRST], 2, true, read))
    expect(shownKeys(conversation)).toEqual(["user:prompt", "agent:first"])
    expect(nextRead(conversation)).toBeNull()
  })

  test("a live-only delta keeps every row it did not touch the same object", () => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, false)
    for (const frame of [...liveFrames(PROMPT), ...liveFrames(FIRST)]) conversation = applyLive(conversation, update(frame), null)
    const before = conversation.shown.entities["user:prompt"]
    conversation = applyLive(conversation, update(chunk("agent", "first", " More.")), null)
    expect(conversation.shown.entities["user:prompt"]).toBe(before)
    expect(textOf(conversation.shown.entities["agent:first"])).toBe("First answer. More.")
  })

  test("a child with nothing saved, dropped, or injected shows its live transcript without a copy", () => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, false)
    for (const frame of [...liveFrames(PROMPT), ...liveFrames(FIRST)]) conversation = applyLive(conversation, update(frame), null)
    expect(conversation.shown.entities).toBe(conversation.live.entities)
    expect(conversation.shown.turns).toBe(conversation.live.turns)
  })

  test("a rewrite keeps a call that waits on an ask, and the message that owns it", () => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, true)
    const read = nextRead(conversation)!
    conversation = applyPage(startRead(conversation, read), read, answer(HISTORY, 2, false, read))
    conversation = applyLive(conversation, update(chunk("agent", "asking", "Running the tests.")), null)
    conversation = applyLive(conversation, update({ ...call("waiting", "asking"), _meta: { caudra: { toolName: "shell", messageId: "asking", stage: "awaitingApproval" } } } as SessionUpdate), null)
    conversation = applySave(conversation, { type: "task_transcript_saved", taskId: CHILD, invocationId: INVOCATION, messages: 2, snapshotId: "snapshot-2", rewritten: true })
    expect(shownKeys(conversation)).toEqual(["agent:asking", "tool:waiting"])
  })

  test("a failed read reads again only once asked, and a page answering it clears the failure", () => {
    const read = nextRead(newConversation(CHILD, CHILD_SESSION, null, true))!
    const failed = applyReadFailed(startRead(newConversation(CHILD, CHILD_SESSION, null, true), read))
    const asked = applyEarlier(failed)
    const retried = nextRead(asked)!
    const answered = applyPage(startRead(asked, retried), retried, answer(HISTORY, 2, false, retried))

    expect(failed.history.failed).toBe(true)
    expect(nextRead(failed)).toBeNull()
    expect(retried.position).toBe("end")
    expect(answered.history.failed).toBe(false)
  })

  test("a prompt streamed live runs its turn until the next prompt, and the last until the child ends", () => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, false)
    for (const frame of [...liveFrames(PROMPT), ...liveFrames(FIRST)]) conversation = applyLive(conversation, update(frame), PROMPTED_AT)
    expect(turnFacts(conversation.shown, "user:prompt")).toMatchObject({ running: true, sentAt: PROMPTED_AT })
    for (const frame of [...liveFrames(GUIDANCE), ...liveFrames(LAST)]) conversation = applyLive(conversation, update(frame), GUIDED_AT)
    expect(turnFacts(conversation.shown, "user:prompt")).toMatchObject({ running: false, durationMs: GUIDED_AT - PROMPTED_AT })
    expect(turnFacts(conversation.shown, "user:guidance")?.running).toBe(true)
    conversation = applyEnd(conversation, ENDED_AT)
    expect(turnFacts(conversation.shown, "user:guidance")).toMatchObject({ running: false, durationMs: ENDED_AT - GUIDED_AT })
  })

  test("a child that stops before its summary leaves no empty thought", () => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, false)
    for (const frame of liveFrames(PROMPT)) conversation = applyLive(conversation, update(frame), PROMPTED_AT)
    const start = { ...chunk("thought", "first:thought:0", ""), _meta: { caudra: { thinkingProgress: { estimatedTokens: null } } } }
    conversation = applyLive(conversation, update(start), PROMPTED_AT)
    expect(shownKeys(conversation)).toEqual(EXPECTED_KEYS.slice(0, 2))
    expect(shownKeys(applyEnd(conversation, ENDED_AT))).toEqual(["user:prompt"])
  })

  test("a prompt from a load keeps no time, as no one knows when it came", () => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, false)
    for (const frame of liveFrames(PROMPT)) conversation = applyLive(conversation, update(frame), null)
    conversation = applyEnd(conversation, ENDED_AT)
    expect(turnFacts(conversation.shown, "user:prompt")).toEqual({ running: false })
  })

  test("saved pages keep when a turn seen live ran and how long its thinking took", () => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, true)
    for (const frame of [...liveFrames(PROMPT), ...liveFrames(THINKING), ...liveFrames(FIRST)]) conversation = applyLive(conversation, update(frame), PROMPTED_AT)
    conversation = applyLive(conversation, structured({ type: "thinkingDuration", messageId: "first", durationMs: THOUGHT_MS }), PROMPTED_AT)
    const read = nextRead(conversation)!
    conversation = applyPage(startRead(conversation, read), read, answer(HISTORY, 2, false, read))
    expect(shownKeys(conversation)).toEqual(EXPECTED_KEYS.slice(0, 3))
    expect(turnFacts(conversation.shown, "user:prompt")).toMatchObject({ running: true, sentAt: PROMPTED_AT })
    const thought = conversation.shown.entities["thought:first:thought:0"]
    expect(thought?.type === "message" && thought.durationMs).toBe(THOUGHT_MS)
    const again = applyLive(conversation, update(chunk("agent", "first", "")), PROMPTED_AT)
    expect(again.shown.entities["thought:first:thought:0"]).toBe(thought)
    conversation = applyEnd(conversation, ENDED_AT)
    expect(turnFacts(conversation.shown, "user:prompt")).toMatchObject({ running: false, durationMs: ENDED_AT - PROMPTED_AT })
  })

  test("a saved turn draws anew when only what it used changed", () => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, true)
    for (const frame of liveFrames(PROMPT)) conversation = applyLive(conversation, update(frame), PROMPTED_AT)
    const read = nextRead(conversation)!
    conversation = applyPage(startRead(conversation, read), read, answer(HISTORY, 2, false, read))
    conversation = applyLive(conversation, structured({ type: "turnUsage", usage: USAGE, costUsd: null, model: MODEL, provider: PROVIDER }), GUIDED_AT)
    expect(turnFacts(conversation.shown, "user:prompt")?.tokens).toMatchObject({ inputTokens: USAGE.input_tokens, outputTokens: USAGE.output_tokens })
  })

  test("a reload shows how long each saved turn took, as its page carries it", () => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, true)
    const read = nextRead(conversation)!
    const page = answer(HISTORY, HISTORY.length, true, read)
    const totals: StructuredEvent = { type: "turnTotals", messageId: PROMPT.part.id, usage: USAGE, costUsd: null, model: MODEL, provider: PROVIDER, durationMs: SAVED_TURN_MS }
    const updates = page.updates.map((value) => (value.sessionUpdate === "tool_call_update" ? carrying(value, totals) : value))
    conversation = applyPage(startRead(conversation, read), read, { ...page, updates })
    expect(turnFacts(conversation.shown, "user:prompt")).toMatchObject({ running: false, durationMs: SAVED_TURN_MS })
    expect(turnFacts(conversation.shown, "user:guidance")?.durationMs).toBeUndefined()
  })

  test("a reload shows each decision a saved page carries on the item it hosts", () => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, true)
    const read = nextRead(conversation)!
    const page = answer(HISTORY, HISTORY.length, true, read)
    const updates = (page.updates as SessionUpdate[]).map((value) => {
      if (value.sessionUpdate === "tool_call") return hostingDecisions(value, CHECKED)
      if (value.sessionUpdate === "agent_message_chunk" && value.messageId === FIRST.part.id) return hostingDecisions(value, RECALLED)
      return value
    })
    conversation = applyPage(startRead(conversation, read), read, { ...page, updates })
    const summaries = (key: string) => conversation.shown.entities[key]?.decisions?.map((decision) => decision.state === "settled" && decision.summary)
    expect(summaries(`tool:${CALL_ID}`)).toEqual([CHECKED.summary])
    expect(summaries(`agent:${FIRST.part.id}`)).toEqual([RECALLED.summary])
    expect(summaries(`agent:${LAST.part.id}`)).toBeUndefined()
  })

  test("have holds at most the ids a request takes, each within its byte bound", () => {
    let conversation = newConversation(CHILD, CHILD_SESSION, null, true)
    conversation = applyLive(conversation, update(chunk("agent", "x".repeat(MAX_HAVE_ID_BYTES + 1), "Too long.")), null)
    for (let index = 0; index <= MAX_HAVE_IDS; index++) conversation = applyLive(conversation, update(chunk("agent", `message-${index}`, ".")), null)
    const have = unplaced(conversation)
    expect(have).toHaveLength(MAX_HAVE_IDS)
    expect(have.every((id) => new TextEncoder().encode(id).length <= MAX_HAVE_ID_BYTES)).toBe(true)
  })
})
