import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import type { SessionUpdate } from "@agentclientprotocol/sdk"

import type { CardHints, ToolPreview } from "@/acp/structured"
import { chatStory, effects, given, LOAD_SIDE_EFFECTS, loads, message, model, reconnects, says, SELF, selfReady, SESSION, staysPut, type ChatStep } from "@/chat/machine/fixtures"
import type { ChatModel } from "@/chat/machine/model"
import { toolKey } from "@/chat/draft"
import { headerOf, shownCommand } from "@/chat/tools/model"
import type { ToolCallState } from "@/chat/types"

const PROMPT = "p1"
const CALL = "call-1"
const WRITING = "Writing command"
const SHELL_CARD: CardHints = { collapsed: false, compact: false, write: false, row: false, live: null, label: WRITING, family: "shell", verbs: { plain: "Run", present: "Running", past: "Ran" }, window: true }
const COMMAND = 'echo "alpha" && echo "beta gamma"'
/** `COMMAND` as the server decodes it, a fragment a frame. The model split
 * `\"` across two of them, and the server sends nothing of an escape until
 * it ends, so a fragment can end just before one or start with its character. */
const FRAGMENTS = ["echo ", '"alpha', '" && echo ', '"beta gam', 'ma"']
const PREFIXES = FRAGMENTS.map((_, at) => FRAGMENTS.slice(0, at + 1).join(""))
/** The header the server names while the command is short enough to read in one row. */
const HEADER = "echo"
const SIZE = "1 line"
const RETRIED = "ls -la"
const FIXTURES = new URL("../fixtures/structured/", import.meta.url)
const FIELDS = ["preview", "size", "body", "roster", "todos", "patch"] as const

type ToolUpdate = Extract<SessionUpdate, { sessionUpdate: "tool_call" | "tool_call_update" }>

const NOTHING_NEW: ToolPreview = { preview: null, size: null, body: null, roster: null, todos: null, patch: null, delegations: [], complete: false }

function wire(status: "pending" | "in_progress" | "completed" | "failed" | null, meta: Record<string, unknown> = {}, sessionUpdate: "tool_call" | "tool_call_update" = "tool_call_update", fields: Record<string, unknown> = {}): ToolUpdate {
  return { sessionUpdate, toolCallId: CALL, ...(status === null ? {} : { status }), ...fields, _meta: { caudra: { toolName: "shell", ...meta } } } as ToolUpdate
}

/** A frame of the call's preview, which says only what changed. */
function frame(fields: Partial<ToolPreview>): ToolUpdate {
  return wire(null, { card: SHELL_CARD, preview: { ...NOTHING_NEW, ...fields } })
}

const drafted = wire(null, { stage: "drafting", card: SHELL_CARD }, "tool_call", { title: WRITING })
const written = [frame({ preview: HEADER, size: SIZE, body: FRAGMENTS[0] }), ...FRAGMENTS.slice(1).map((body) => frame({ body }))]
const startedEarly = wire("in_progress", { stage: null, provenance: "early" }, "tool_call_update", { title: "", rawInput: { command: COMMAND } })
const started = wire("in_progress", { stage: null }, "tool_call_update", { rawInput: { command: COMMAND } })
const completed = wire("completed", { durationMs: 1, output: { Plain: { text: "alpha\nbeta gamma\n" } } })
const resetMidFlight = wire("failed", { outcome: "cancelled", provenance: "abandoned", abandoned: { reason: "stream_reset", finished: false }, structuredOnly: true })
const clearedDraft = wire(null, { provenance: null, abandoned: null, outcome: null, stage: "drafting", card: SHELL_CARD, structuredOnly: true }, "tool_call", { title: WRITING })
const cancelledDraft = wire("failed", { outcome: "cancelled" })
/** A preview too large to send inline, which the page fetches by its handle. */
const deferred = wire(null, { card: SHELL_CARD, preview: { deferred: true, bytes: 300_000, handle: "large" } })

interface Shown {
  command: string | null
  target: string
}

function shownOf(call: ToolCallState): Shown {
  return { command: shownCommand(call), target: headerOf(call).target }
}

function previewOf(call: ToolCallState): ToolPreview | undefined {
  const preview = call.structured?.preview
  return preview === undefined || "deferred" in preview ? undefined : preview
}

function callOf(current: ChatModel): ToolCallState {
  const item = current.sessions[SESSION]!.entities[toolKey(CALL)]
  if (item?.type !== "tool") throw new Error(`${CALL} is not shown`)
  return item.call
}

function told(update: ToolUpdate): ChatStep[] {
  return [says(SESSION, update), message({ type: "FlushDue" }), effects.ignore("ScheduleFlush")]
}

function turnStarts(): ChatStep[] {
  return [...selfReady(), message({ type: "TurnStarted", key: SELF, channel: 1, sessionId: SESSION, promptId: PROMPT })]
}

/** What the card shows after each of `updates`, told one at a time. */
function shownAfterEach(updates: readonly ToolUpdate[]): Shown[] {
  const seen: Shown[] = []
  chatStory(given(), ...turnStarts(), ...updates.flatMap((update) => [...told(update), model((current) => void seen.push(shownOf(callOf(current))))]))
  return seen
}

function finalCall(updates: readonly ToolUpdate[], ...after: ChatStep[]): ToolCallState {
  return callOf(chatStory(given(), ...turnStarts(), ...updates.flatMap(told), ...after))
}

describe("a command the model is still writing", () => {
  test("grows by each fragment, an escape split across two of them, and never loses what it showed", () => {
    const seen = shownAfterEach([drafted, ...written])

    expect(seen.map((shown) => shown.command)).toEqual([null, ...PREFIXES])
    expect(seen.slice(1).map((shown) => shown.target)).toEqual(PREFIXES.map(() => HEADER))
  })

  test("shows the whole command once when it starts, and keeps it through the run", () => {
    const updates = [drafted, ...written, frame({ complete: true }), started, completed]
    const seen = shownAfterEach(updates)

    expect(seen.slice(-3).map((shown) => shown.command)).toEqual([COMMAND, COMMAND, COMMAND])
    expect(previewOf(finalCall(updates))?.body).toBe(COMMAND)
  })

  test("keeps its command and header when an early start clears the title", () => {
    expect(shownOf(finalCall([drafted, ...written, startedEarly]))).toEqual({ command: COMMAND, target: HEADER })
  })

  test("keeps what it wrote when a reset stream leaves its early run behind", () => {
    const left = finalCall([drafted, ...written, frame({ complete: true }), startedEarly, resetMidFlight])

    expect(left.provenance).toBe("abandoned")
    expect(shownOf(left).command).toBe(COMMAND)
    expect(previewOf(left)?.body).toBe(COMMAND)
  })

  test("keeps what it wrote past a preview too large to send inline", () => {
    expect(shownOf(finalCall([drafted, ...written, deferred])).command).toBe(COMMAND)
  })

  test.each<[string, ToolUpdate[]]>([
    ["a retry writes again the call it left behind", [drafted, ...written, startedEarly, resetMidFlight, clearedDraft]],
    ["a retry writes again the draft a reset stream cancelled", [drafted, ...written, cancelledDraft, drafted]],
    ["the page never saw it announced before a retry wrote it again", [...written, cancelledDraft, drafted]],
  ])("starts over, keeping nothing of the old preview, when %s", (_name, before) => {
    const seen = shownAfterEach([...before, frame({ body: RETRIED })])

    expect(seen.at(-2)!.command).toBeNull()
    expect(seen.at(-1)!.command).toBe(RETRIED)
    expect(previewOf(finalCall([...before, frame({ body: RETRIED })]))).toEqual({ ...NOTHING_NEW, body: RETRIED })
  })
})

describe("a preview frame that leaves a field as it was", () => {
  const fixture = (name: string): ToolPreview => JSON.parse(readFileSync(new URL(`preview-${name}.json`, FIXTURES), "utf8")).preview

  test.each(FIELDS)("keeps %s", (field) => {
    const sent = fixture(field)
    const preview = previewOf(finalCall([drafted, frame(sent), frame(fixture("delegations")), frame(fixture("complete"))]))

    expect(preview?.[field]).toEqual(sent[field])
  })
})

/** Reconnects, which loads the open session again, answered with `updates`. */
function reloadsWith(updates: readonly ToolUpdate[]): ChatStep[] {
  return [
    ...reconnects(),
    staysPut(SESSION),
    effects.ignore("RefreshProjects"),
    ...updates.flatMap((update) => [says(SESSION, update), effects.ignore("Held")]),
    loads(SESSION),
    effects.ignore(...LOAD_SIDE_EFFECTS),
  ]
}

test("a reload while the command is written shows it once", () => {
  const call = finalCall([drafted, ...written], ...reloadsWith([drafted, ...written]))

  expect(shownOf(call).command).toBe(COMMAND)
})
