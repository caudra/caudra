import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import type { SessionUpdate } from "@agentclientprotocol/sdk"

import { structuredEventNotificationSchema } from "@/acp/structured"
import { chatStory, DIR, effects, given, LOAD_SIDE_EFFECTS, loads, message, model, opens, reconnects, says, SELF, selfReady, SESSION, staysPut, type ChatStep } from "@/chat/machine/fixtures"
import type { ChatModel } from "@/chat/machine/model"
import { ABANDONED_FINISHED, ARGUMENTS_CHANGED, headerOf, isFailure, PROVENANCE_LABELS, STATE_LABELS } from "@/chat/tools/model"
import { clears } from "@/chat/calls"
import { callFields, toolKey } from "@/chat/draft"
import { emptySession, reduce } from "@/chat/reducer"
import { turnFacts } from "@/chat/turn/facts"
import { NO_USAGE, turnUsage } from "@/chat/turns"
import type { ChatEvent, Provenance, ToolCallState } from "@/chat/types"

const PROMPT = "p1"
const CALL = "call-1"
const TOOK_MS = 42
const RECORDED = new URL("../../../e2e/fixtures/early/", import.meta.url)
const SHELL = { toolName: "shell" }
const STARTED_AT = 1_000
const ADOPTED_AT = 5_000
const PRINTED = "Compiling caudra\n"
/** What the server labels a shell call while the model writes it, the first time or again. */
const FIRST_DRAFT_LABEL = "Writing command"

type Meta = Record<string, unknown>
type ToolUpdate = Extract<SessionUpdate, { sessionUpdate: "tool_call" | "tool_call_update" }>
interface Frame {
  method: string
  params: { sessionId: string; update?: SessionUpdate } & Record<string, unknown>
}

/** An update on `CALL` whose status and `_meta.caudra` are `status` and `meta`. */
function wire(status: "pending" | "in_progress" | "completed" | "failed" | null, meta: Meta = {}, sessionUpdate: "tool_call" | "tool_call_update" = "tool_call_update", fields: Meta = {}): ToolUpdate {
  return { sessionUpdate, toolCallId: CALL, ...(status === null ? {} : { status }), ...(sessionUpdate === "tool_call" ? { title: CALL } : {}), ...fields, _meta: { caudra: { ...SHELL, ...meta } } } as ToolUpdate
}

/** A draft update naming the command the call will run, as the server previews it. */
function previewed(command: string): ToolUpdate {
  return wire(null, { preview: { preview: command, size: null, body: null, roster: null, todos: null, patch: null, delegations: [], complete: false } })
}

const drafted = wire(null, { stage: "drafting" }, "tool_call")
/** The call as a page that attaches mid-turn hears of it, after updates on it. */
const announced = wire(null, {}, "tool_call")
const pending = wire("pending")
const early = wire("in_progress", { stage: null, provenance: "early" })
const adopted = wire(null, { provenance: "adopted", stage: null, structuredOnly: true })
const completed = wire("completed", { durationMs: TOOK_MS, output: { Plain: { text: "done" } } })
const adoptedDone = wire("completed", { provenance: "adopted", stage: null, structuredOnly: true })
const revisedDone = wire("completed", { provenance: "adopted", revised: true, stage: null, structuredOnly: true })
const cancelled = wire("failed", { outcome: "cancelled", durationMs: TOOK_MS })
const adoptedCancelled = wire("failed", { provenance: "adopted", stage: null, structuredOnly: true })
const resetMidFlight = wire("failed", { outcome: "cancelled", provenance: "abandoned", abandoned: { reason: "stream_reset", finished: false }, structuredOnly: true })
const unclaimed = wire("completed", { provenance: "abandoned", abandoned: { reason: "not_claimed", finished: true }, structuredOnly: true })
const timedOut = wire("failed", { outcome: "timeout", durationMs: TOOK_MS })
const resetFinished = wire("failed", { provenance: "abandoned", abandoned: { reason: "stream_reset", finished: true }, structuredOnly: true })
const clearedDraft = wire(null, { provenance: null, abandoned: null, outcome: null, stage: "drafting", structuredOnly: true }, "tool_call")
const written = wire(null, { stage: null })
const started = wire("in_progress", { stage: null })
const stopLeft = wire("failed", { provenance: "abandoned", abandoned: { reason: "turn_ended", finished: false }, structuredOnly: true })
const backoffLeft = wire("failed", { provenance: "abandoned", abandoned: { reason: "stream_reset", finished: false }, structuredOnly: true })
const doneLeft = wire("completed", { provenance: "abandoned", abandoned: { reason: "turn_ended", finished: true }, structuredOnly: true })
const newerReason = wire("completed", { provenance: "abandoned", abandoned: { reason: "a_reason_from_a_newer_build", finished: true }, structuredOnly: true })
const earlyAgain = wire("in_progress", { provenance: "early", abandoned: null, outcome: null, stage: null }, "tool_call_update", { title: "" })

const event = (update: SessionUpdate): ChatEvent => ({ type: "update", update })

function callOf(current: ChatModel, id = CALL): ToolCallState {
  const item = current.sessions[SESSION]!.entities[toolKey(id)]
  if (item?.type !== "tool") throw new Error(`${id} is not shown`)
  return item.call
}

function flushed(...told: ChatStep[]): ChatStep[] {
  return [...told, message({ type: "FlushDue" }), effects.ignore("ScheduleFlush")]
}

const SETTLED_PROVENANCE: ReadonlySet<Provenance> = new Set(["adopted", "abandoned"])

/** Tells the updates one at a time, and checks after each what holds of every
 * row: a call left behind never reads as failed, only an early call carries
 * the chip, and a call taken or left stays so until a new run clears it. */
function tells(updates: readonly ToolUpdate[]): ChatStep[] {
  let before: Provenance = "ordinary"
  return updates.flatMap((update) => [
    ...flushed(says(SESSION, update)),
    model((current) => {
      const call = callOf(current)
      const parts = headerOf(call)
      expect(parts.chips.length > 0).toBe(call.provenance === "early")
      if (call.wire.outcome === "cancelled") expect(parts.tone).not.toBe("failed")
      if (SETTLED_PROVENANCE.has(before) && !clears(callFields(update, update._meta).said)) expect(call.provenance).toBe(before)
      before = call.provenance
      if (call.provenance !== "abandoned") return
      expect(parts.tone).not.toBe("failed")
      expect([PROVENANCE_LABELS.abandoned, ABANDONED_FINISHED]).toContain(parts.state)
      expect(isFailure(call)).toBe(false)
    }),
  ])
}

function turnStarts(): ChatStep[] {
  return [...selfReady(), message({ type: "TurnStarted", key: SELF, channel: 1, sessionId: SESSION, promptId: PROMPT })]
}

function finalCall(updates: readonly ToolUpdate[]): ToolCallState {
  return callOf(chatStory(given(), ...turnStarts(), ...tells([drafted, ...updates])))
}

/** What a row ends as, apart from the text it shows. */
function ending(call: ToolCallState) {
  const { execution, provenance, revised, abandoned, outcome } = call
  const { state, qualifier, chips, tone } = headerOf(call)
  return { execution, provenance, revised, abandoned, outcome, state, qualifier, chips, tone }
}

/** The orderings the wire can give one sequence: as the server sends it after
 * the draft, after a pending status that comes before the call exists, and
 * as a page that attached mid-turn hears it, with the call announced only
 * after any number of its updates. */
function orderings(sequence: readonly ToolUpdate[]): [string, ToolUpdate[]][] {
  const late = sequence.map((_, at): [string, ToolUpdate[]] => [`announced after ${at + 1} of its updates`, [...sequence.slice(0, at + 1), announced, ...sequence.slice(at + 1)]])
  return [["after its draft", [drafted, ...sequence]], ["after a pending status", [pending, drafted, ...sequence]], ...late]
}

/** The sequences of `_meta.caudra` keys the server documents for an early call (schema.md 1.5). */
const SEQUENCES: [string, ToolUpdate[]][] = [
  ["adopted while it runs", [early, adopted, completed]],
  ["adopted once it finished", [early, completed, adoptedDone]],
  ["adopted with revised arguments", [early, completed, revisedDone]],
  ["cancelled mid-flight, then adopted", [early, cancelled, adoptedCancelled]],
  ["abandoned mid-flight by a reset stream", [early, resetMidFlight]],
  ["abandoned mid-flight, then its run answered", [early, resetMidFlight, cancelled]],
  ["finished, never claimed", [early, completed, unclaimed]],
  ["failed, left behind by a reset stream", [early, timedOut, resetFinished]],
  ["cancelled by a stop, then left behind as the turn ended", [early, cancelled, resetFinished]],
  ["abandoned, then written again by a retry", [early, resetMidFlight, clearedDraft, written, started, completed]],
  ["abandoned, then started early again by a retry", [early, resetMidFlight, earlyAgain]],
  ["started by its whole response", [started, completed]],
  ["cut off by a stop, then left behind as its turn ended", [early, cancelled, stopLeft]],
  ["running when a retry backoff starts, then left behind", [early, cancelled, backoffLeft]],
  ["done, then left behind as its turn ended", [early, completed, doneLeft]],
  ["left behind for a reason this page does not know", [early, completed, newerReason]],
]

const ENDINGS: Record<string, Partial<ReturnType<typeof ending>>> = {
  "adopted while it runs": { execution: "succeeded", provenance: "adopted", revised: undefined, state: STATE_LABELS.succeeded, qualifier: null },
  "adopted once it finished": { execution: "succeeded", provenance: "adopted", revised: undefined, state: STATE_LABELS.succeeded, qualifier: null },
  "adopted with revised arguments": { execution: "succeeded", provenance: "adopted", revised: true, state: STATE_LABELS.succeeded, qualifier: ARGUMENTS_CHANGED },
  "cancelled mid-flight, then adopted": { execution: "cancelled", provenance: "adopted", revised: undefined, state: STATE_LABELS.cancelled, qualifier: STATE_LABELS.cancelled, tone: null },
  "abandoned mid-flight by a reset stream": { execution: "cancelled", provenance: "abandoned", abandoned: { reason: "stream_reset", finished: false }, state: PROVENANCE_LABELS.abandoned, qualifier: PROVENANCE_LABELS.abandoned, tone: null },
  "abandoned mid-flight, then its run answered": { execution: "cancelled", provenance: "abandoned", abandoned: { reason: "stream_reset", finished: false }, state: PROVENANCE_LABELS.abandoned, tone: null },
  "finished, never claimed": { execution: "succeeded", provenance: "abandoned", abandoned: { reason: "not_claimed", finished: true }, state: ABANDONED_FINISHED, qualifier: ABANDONED_FINISHED, tone: null },
  "failed, left behind by a reset stream": { execution: "failed", outcome: "timeout", provenance: "abandoned", abandoned: { reason: "stream_reset", finished: true }, state: ABANDONED_FINISHED, tone: null },
  "cancelled by a stop, then left behind as the turn ended": { execution: "cancelled", provenance: "abandoned", abandoned: { reason: "stream_reset", finished: true }, state: PROVENANCE_LABELS.abandoned, qualifier: PROVENANCE_LABELS.abandoned, tone: null },
  "abandoned, then written again by a retry": { execution: "succeeded", provenance: "ordinary", abandoned: undefined, outcome: undefined, state: STATE_LABELS.succeeded, chips: [] },
  "abandoned, then started early again by a retry": { execution: "running", provenance: "early", abandoned: undefined, outcome: undefined, chips: ["early"] },
  "started by its whole response": { execution: "succeeded", provenance: "ordinary", state: STATE_LABELS.succeeded, chips: [] },
  "cut off by a stop, then left behind as its turn ended": { execution: "cancelled", provenance: "abandoned", abandoned: { reason: "turn_ended", finished: false }, state: PROVENANCE_LABELS.abandoned, tone: null },
  "running when a retry backoff starts, then left behind": { execution: "cancelled", provenance: "abandoned", abandoned: { reason: "stream_reset", finished: false }, state: PROVENANCE_LABELS.abandoned, tone: null },
  "done, then left behind as its turn ended": { execution: "succeeded", provenance: "abandoned", abandoned: { reason: "turn_ended", finished: true }, state: ABANDONED_FINISHED, tone: null },
  "left behind for a reason this page does not know": { execution: "succeeded", provenance: "abandoned", abandoned: { reason: "other", finished: true }, state: ABANDONED_FINISHED },
}

describe("an early call, told update by update in every order the wire can give", () => {
  describe.each(SEQUENCES)("%s", (name, sequence) => {
    test.each(orderings(sequence))("%s", (_order, updates) => {
      const final = chatStory(given(), ...turnStarts(), ...tells(updates))

      expect(ending(callOf(final))).toMatchObject(ENDINGS[name])
    })
  })
})

describe("an early call, told update by update as the server sends it", () => {
  test("a call adopted while it runs keeps the clock of its early start, what it printed, and loses its chip", () => {
    const printed: ChatEvent = { type: "structured", notification: { sessionId: SESSION, runId: null, event: { type: "shellOutput", toolCallId: CALL, tail: PRINTED, bytes: PRINTED.length } } }
    const startedEarly = reduce(emptySession(SESSION, DIR), [drafted, early].map(event).concat(printed), STARTED_AT)
    const call = reduce(startedEarly, [event(adopted)], ADOPTED_AT).entities[toolKey(CALL)]

    expect(call).toMatchObject({ call: { startedAt: STARTED_AT, tail: PRINTED, provenance: "adopted", execution: "running" } })
    expect(call?.type === "tool" && headerOf(call.call).chips).toEqual([])
  })

  test.each<[string, ToolUpdate[], ToolCallState["provenance"]]>([
    ["a terminal update without provenance", [early, resetMidFlight, cancelled], "abandoned"],
    ["a late start that still says early", [early, completed, unclaimed, early], "abandoned"],
    ["a second terminal update", [early, completed, adoptedDone, completed], "adopted"],
    ["an abandonment after its adoption", [early, completed, adoptedDone, unclaimed], "adopted"],
    ["an adoption after its abandonment", [early, completed, unclaimed, adoptedDone], "abandoned"],
  ])("a call once taken or left stays so after %s", (_name, updates, provenance) => {
    const call = finalCall(updates)

    expect(call.provenance).toBe(provenance)
    expect(call.abandoned === undefined).toBe(provenance !== "abandoned")
  })

  test("a revision that reaches a call already left behind changes nothing", () => {
    expect(finalCall([early, completed, unclaimed, revisedDone]).revised).toBeUndefined()
  })

  test("the clearing update resets the run: no clock, no output, no outcome", () => {
    const cutOff = wire("failed", { outcome: "cancelled", durationMs: TOOK_MS, output: { Plain: { text: PRINTED } } })
    const final = chatStory(given(), ...turnStarts(), ...tells([drafted, early, cutOff, resetMidFlight, clearedDraft]))
    const call = callOf(final)

    expect(call).toMatchObject({ execution: "drafting", provenance: "ordinary", content: [] })
    expect(call.startedAt).toBeUndefined()
    expect(call.durationMs).toBeUndefined()
    expect(call.structured?.output).toBeUndefined()
    expect(final.sessions[SESSION]!.openCalls).toEqual([toolKey(CALL)])
  })

  const OLD_COMMAND = "cargo clippy"
  const NEW_COMMAND = "cargo clippy --fix"
  const startedWith = wire("in_progress", { stage: null, provenance: "early" }, "tool_call_update", { title: "", rawInput: { command: OLD_COMMAND } })
  const startedAgain = wire("in_progress", { stage: null, provenance: "early" }, "tool_call_update", { title: "" })

  test.each<[string, ToolUpdate[], string]>([
    ["the retry drafts and previews it before it starts", [drafted, previewed(OLD_COMMAND), startedWith, resetMidFlight, clearedDraft, previewed(NEW_COMMAND), startedAgain], NEW_COMMAND],
    ["announced first, once the retry previews its command", [drafted, previewed(OLD_COMMAND), startedWith, resetMidFlight, earlyAgain, previewed(NEW_COMMAND)], NEW_COMMAND],
    ["announced only after the retry", [previewed(OLD_COMMAND), startedWith, resetMidFlight, earlyAgain, previewed(NEW_COMMAND), announced], NEW_COMMAND],
  ])("a call started early again with an empty title keeps a target when %s", (_name, updates, target) => {
    const call = callOf(chatStory(given(), ...turnStarts(), ...tells(updates)))

    expect(call.title).toBe("")
    expect(call.rawInput).toBeUndefined()
    expect(headerOf(call).target).toBe(target)
  })

  test("an early start that overtakes the draft keeps its provenance once the draft arrives", () => {
    const final = chatStory(given(), ...turnStarts(), ...tells([early, drafted, adopted]))

    expect(callOf(final)).toMatchObject({ execution: "running", provenance: "adopted" })
  })
})

/** The recorded frames of `name`, as the page's socket would deliver them to `update`,
 * each flushed as it arrives, or held for the load it answers. */
function recorded(name: string, held = false, lines = Infinity): ChatStep[] {
  return delivered(framesOf(name).slice(0, lines), held)
}

function framesOf(name: string): string[] {
  return readFileSync(new URL(name, RECORDED), "utf8")
    .split("\n")
    .filter((line) => line.trim() !== "")
}

function delivered(lines: readonly string[], held: boolean): ChatStep[] {
  return lines.flatMap((line) => {
    const frame = JSON.parse(line) as Frame
    const delivered = (step: ChatStep) => (held ? [step, effects.ignore("Held")] : flushed(step))
    if (frame.method === "session/update") return delivered(says(SESSION, frame.params.update!))
    const parsed = structuredEventNotificationSchema.safeParse({ ...frame.params, sessionId: SESSION })
    if (!parsed.success) return []
    return delivered((run) => message({ type: "ReceivedStructured", key: SELF, channel: run.model.links[SELF]!.channel!, notification: parsed.data })(run))
  })
}

function calls(current: ChatModel): Record<string, Partial<ToolCallState>> {
  const session = current.sessions[SESSION]!
  return Object.fromEntries(
    Object.values(session.entities).flatMap((item) =>
      item.type === "tool" ? [[item.id, { execution: item.call.execution, provenance: item.call.provenance, revised: item.call.revised, durationMs: item.call.durationMs }]] : []
    )
  )
}

const RECORDED_ROWS: Record<string, Partial<ToolCallState>> = {
  "call-adopted": { execution: "succeeded", provenance: "adopted", revised: undefined, durationMs: TOOK_MS },
  "call-revised": { execution: "succeeded", provenance: "adopted", revised: true, durationMs: TOOK_MS },
  "call-abandoned": { execution: "succeeded", provenance: "ordinary", revised: undefined, durationMs: TOOK_MS },
  "call-ordinary": { execution: "succeeded", provenance: "ordinary", revised: undefined, durationMs: TOOK_MS },
}

/** Opens the session and answers its load with the recorded replay `lines`. */
function reloads(lines: readonly string[]): ChatStep[] {
  return [
    message({ type: "OpenedSession", listed: { id: SESSION, cwd: DIR, title: null }, placement: "retarget" }),
    effects.expect("ShowSession", { sessionId: SESSION }),
    opens(SELF),
    effects.ignore("SetServerFeatures"),
    staysPut(SESSION),
    ...delivered(lines, true),
    loads(SESSION),
    effects.ignore(...LOAD_SIDE_EFFECTS),
  ]
}

/** Reconnects, which loads the open session again, answered with `lines`. */
function reloadsAgain(lines: readonly string[]): ChatStep[] {
  return [
    ...reconnects(),
    staysPut(SESSION),
    effects.ignore("RefreshProjects"),
    ...delivered(lines, true),
    loads(SESSION),
    effects.ignore(...LOAD_SIDE_EFFECTS),
  ]
}

/** Up to the reset of the first response: `call-abandoned` was cut off mid-flight. */
const AT_RESET = 16
/** Recorded lines of `batch.jsonl`: the draft, the batch's own start with its roster, the left-out child's abandonment, the end. */
const BATCH_ANNOUNCED = 2
const BATCH_STARTED = 7
const BATCH_CHILD_LEFT = 10
const BATCH_FINISHED = 13

/** Each row of a batch, as its summary and provenance. */
function batchRows(batch: ToolCallState): [string, Provenance | undefined][] {
  const output = batch.structured?.output
  return output !== undefined && "Batch" in output ? output.Batch.entries.map((entry) => [entry.summary, entry.provenance]) : []
}

/** Up to the retry's draft of `call-ordinary`, while `call-abandoned` is written again. */
const ORDINARY_DRAFTED = 24

describe("the recorded early turn", () => {
  test("at the reset, the finished early calls still carry their chip and the cut-off one reads as abandoned", () => {
    const atReset = chatStory(given(), ...turnStarts(), ...recorded("transcript.jsonl", false, AT_RESET))

    expect(calls(atReset)).toMatchObject({
      "call-adopted": { execution: "succeeded", provenance: "early" },
      "call-revised": { execution: "succeeded", provenance: "early" },
      "call-abandoned": { execution: "cancelled", provenance: "abandoned" },
    })
  })

  test("a call the retry writes again reads, while it is written, as the server labels a first draft", () => {
    const drafting = chatStory(given(), ...turnStarts(), ...recorded("transcript.jsonl", false, ORDINARY_DRAFTED))
    const [again, first] = [callOf(drafting, "call-abandoned"), callOf(drafting, "call-ordinary")].map(headerOf)

    expect(again.execution).toBe("drafting")
    expect(again.verb).toBe(FIRST_DRAFT_LABEL)
    expect({ verb: again.verb, qualifier: again.qualifier }).toEqual({ verb: first.verb, qualifier: first.qualifier })
  })

  test.each<[number, Provenance | undefined]>([
    [BATCH_STARTED, "early"],
    [BATCH_STARTED + 1, "early"],
    [BATCH_STARTED + 2, "early"],
    [BATCH_CHILD_LEFT, "abandoned"],
    [Infinity, "abandoned"],
  ])("a batch keeps, in place, the early child its final response leaves out, through recorded line %d", (line, provenance) => {
    const batch = callOf(chatStory(given(), ...turnStarts(), ...recorded("batch.jsonl", false, line)), "call-batch")

    expect(batchRows(batch)).toEqual([...batchRows(batch).slice(0, 3), ["d.rs", provenance]])
  })

  test("a reload of a finished batch shows the rows of its final response only", () => {
    const [announced, finished] = [BATCH_ANNOUNCED, BATCH_FINISHED].map((line) => framesOf("batch.jsonl")[line - 1])

    expect(batchRows(callOf(chatStory(given(), ...reloads([announced, finished])), "call-batch"))).toEqual([
      ["a.rs", "adopted"],
      ["b.rs", "adopted"],
      ["c.rs", undefined],
    ])
  })

  test("live, it ends as four rows, and its reload shows the same rows", () => {
    const live = chatStory(given(), ...turnStarts(), ...recorded("transcript.jsonl"))
    const reloaded = chatStory(given(), ...reloads(framesOf("replay.jsonl")))

    expect(calls(live)).toEqual(RECORDED_ROWS)
    expect(calls(reloaded)).toEqual(RECORDED_ROWS)
  })
})

const PROMPT_KEY = "user:msg_01m76p5tazeshtsenzrp7h1g4g"
const REPLAYED_USAGE = { inputTokens: 140, outputTokens: 142, cacheWriteTokens: 144, cacheReadTokens: 146, costUsd: 0.75, priced: 1, reports: 1 }
const LIVE_REQUEST: ChatStep = (run) =>
  message({
    type: "ReceivedStructured",
    key: SELF,
    channel: run.model.links[SELF]!.channel!,
    notification: { sessionId: SESSION, runId: 1, event: { type: "turnUsage", usage: { input_tokens: 40, output_tokens: 41, cache_creation_input_tokens: 42, cache_read_input_tokens: 43 }, costUsd: 0.25, model: "claude-test", provider: "anthropic" } },
  })(run)

describe("a reloaded turn's totals", () => {
  test("the footer shows the replayed tokens, cost, model and duration, and the session counts the turn once", () => {
    const reloaded = chatStory(given(), ...reloads(framesOf("replay.jsonl")))
    const session = reloaded.sessions[SESSION]!

    expect(turnFacts(session, PROMPT_KEY)).toEqual({ running: false, model: "anthropic/claude-test", tokens: { inputTokens: 140, outputTokens: 142, cacheWriteTokens: 144, cacheReadTokens: 146 }, costUsd: 0.75, durationMs: 1250 })
    expect(session.totals).toEqual(REPLAYED_USAGE)
  })

  test("a second load shows the same totals rather than adding them again", () => {
    const twice = chatStory(given(), ...reloads(framesOf("replay.jsonl")), ...reloadsAgain(framesOf("replay.jsonl")))

    expect(twice.sessions[SESSION]!.totals).toEqual(REPLAYED_USAGE)
  })

  test("a running turn's totals so far take the requests it completes after the load, each once", () => {
    const [stillRunning] = framesOf("turn-totals.jsonl").slice(-1)
    const replay = [...framesOf("replay.jsonl").slice(0, -1), stillRunning]
    const resumed = chatStory(given(), ...reloads(replay), ...flushed(LIVE_REQUEST))
    const session = resumed.sessions[SESSION]!
    const turn = session.turns.byId[session.turns.owner[PROMPT_KEY]]

    expect(turn.replayed?.durationMs).toBeNull()
    expect(turnUsage(turn)).toEqual({ inputTokens: 180, outputTokens: 183, cacheWriteTokens: 186, cacheReadTokens: 189, costUsd: 1, priced: 1, reports: 1 })
    expect(session.totals).toEqual(turnUsage(turn))
  })

  test("a turn whose reply names no model takes the one its totals name", () => {
    const unattributed = framesOf("replay.jsonl").map((line) => {
      const frame = JSON.parse(line)
      if (frame.params.update?.sessionUpdate === "agent_message_chunk") delete frame.params.update._meta
      return JSON.stringify(frame)
    })
    const session = chatStory(given(), ...reloads(unattributed)).sessions[SESSION]!

    expect(turnFacts(session, PROMPT_KEY)?.model).toBe("claude-test")
  })

  test("a session stored before turns kept their totals shows none, and nothing made up", () => {
    const old = chatStory(given(), ...reloads(framesOf("replay.jsonl").slice(0, -1)))
    const session = old.sessions[SESSION]!

    expect(turnFacts(session, PROMPT_KEY)).toEqual({ running: false, model: "anthropic/claude-test" })
    expect(session.totals).toEqual(NO_USAGE)
  })
})
