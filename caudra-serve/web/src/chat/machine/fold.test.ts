import { afterEach, expect, test } from "bun:test"
import type { ContentBlock, SessionUpdate } from "@agentclientprotocol/sdk"
import { act, createElement } from "react"
import { createRoot } from "react-dom/client"
import { renderToStaticMarkup } from "react-dom/server"

import { DENSITY_KEY, foldsAway, setDensity, standsOut, useDensity, type Density } from "#web/chat/density"
import { toolKey } from "@/chat/draft"
import { chatStory, chunk, effects, given, message, model, says, SELF, selfReady, SESSION, type ChatStep } from "@/chat/machine/fixtures"
import type { ChatModel } from "@/chat/machine/model"
import type { ToolCallState } from "@/chat/types"

const READ_CARD = { collapsed: true, compact: false, write: false, row: true, live: null, label: "Read", family: "file_read" }
const FIRST = "Fix the build."
const SECOND = "Now the tests."
const ELSEWHERE = "Sent from the terminal."
const READS = ["r1", "r2"]
const CHILD = `${SESSION}/child-1`
const THIS_TAB = "chosen-here"
const OTHER_TAB = "chosen-in-another-tab"

globalThis.IS_REACT_ACT_ENVIRONMENT = true

function content(text: string): ContentBlock[] {
  return [{ type: "text", text }]
}

const sent = (promptId: string, text: string): ChatStep[] => [
  message({ type: "SentPrompt", sessionId: SESSION, promptId, messageId: `m-${promptId}`, text, content: content(text) }),
  effects.ignore("Send"),
]

const read = (id: string): ChatStep =>
  says(SESSION, { sessionUpdate: "tool_call", toolCallId: id, title: id, status: "in_progress", _meta: { caudra: { toolName: "file_read", card: READ_CARD } } } as SessionUpdate)

const settles = (id: string): ChatStep => says(SESSION, { sessionUpdate: "tool_call_update", toolCallId: id, status: "completed" })

const flush: ChatStep[] = [message({ type: "FlushDue" }), effects.ignore("ScheduleFlush")]

/** Whether the first turn's work folds under each density. */
function folds(current: ChatModel): Record<Density, boolean> {
  const { turns } = current.sessions[SESSION]!
  const turn = turns.owner[toolKey(READS[0])]
  return { auto: foldsAway(turns, turn, "auto"), compact: foldsAway(turns, turn, "compact"), expanded: foldsAway(turns, turn, "expanded") }
}

const reads = (expected: Record<Density, boolean>): ChatStep => model((current) => expect(folds(current)).toEqual(expected))

/** A sent prompt whose turn read two files, still running. */
function working(): ChatStep[] {
  return [
    ...selfReady(),
    ...sent("p1", FIRST),
    message({ type: "TurnStarted", key: SELF, channel: 1, sessionId: SESSION, promptId: "p1" }),
    ...READS.map(read),
    ...flush,
  ]
}

/** The same turn, ended. */
function ended(): ChatStep[] {
  return [
    ...working(),
    ...READS.map(settles),
    message({ type: "TurnEnded", key: SELF, channel: 1, sessionId: SESSION, promptId: "p1", stopReason: "end_turn", error: null }),
    effects.ignore("EndRun"),
    ...flush,
  ]
}

const NONE = { auto: false, compact: false, expanded: false }
const AT_TURN_END = { auto: false, compact: true, expanded: false }
const AT_NEXT_PROMPT = { auto: true, compact: true, expanded: false }

afterEach(() => {
  setDensity(SESSION, "auto")
  localStorage.removeItem(DENSITY_KEY)
})

test("work folds under no density while its turn runs", () => {
  chatStory(given(), ...working(), reads(NONE))
})

test("once the turn ends only Compact folds its work, and Auto waits for the next prompt", () => {
  chatStory(given(), ...ended(), reads(AT_TURN_END))
})

test.each<[string, ChatStep[]]>([
  ["this page sends", sent("p2", SECOND)],
  ["another client sends", [says(SESSION, chunk("user_message_chunk", ELSEWHERE)), ...flush]],
])("Auto folds the turn's work once the next prompt %s, and Expanded never does", (_, next) => {
  chatStory(given(), ...ended(), ...next, reads(AT_NEXT_PROMPT))
})

test("a guide the server takes mid-run starts the next turn, which folds the work before it under Auto", () => {
  chatStory(
    given(),
    ...working(),
    ...READS.map(settles),
    ...sent("p2", SECOND),
    reads(NONE),
    says(SESSION, chunk("user_message_chunk", SECOND)),
    ...flush,
    reads(AT_NEXT_PROMPT),
    model((current) => expect(current.sessions[SESSION]!.turn?.promptId).toBe("p1"))
  )
})

test("a run no prompt started after the turn leaves its work open under Auto", () => {
  chatStory(given(), ...ended(), message({ type: "TurnStarted", key: SELF, channel: 1, sessionId: SESSION, promptId: null }), ...flush, reads(AT_TURN_END))
})

const finishes = (id: string, status: "completed" | "failed", caudra: Record<string, unknown> = {}): ChatStep =>
  says(SESSION, { sessionUpdate: "tool_call_update", toolCallId: id, status, _meta: { caudra } })

function callOf(current: ChatModel, id: string): ToolCallState {
  const item = current.sessions[SESSION]!.entities[toolKey(id)]
  if (item?.type !== "tool") throw new Error(`${id} is not shown`)
  return item.call
}

test.each<[string, boolean, ChatStep]>([
  ["finishes", false, finishes(READS[0], "completed")],
  ["fails", true, finishes(READS[0], "failed")],
  ["is cancelled", true, finishes(READS[0], "failed", { outcome: "cancelled" })],
  ["is left behind before it finished", true, finishes(READS[0], "failed", { provenance: "abandoned", abandoned: { reason: "stream_reset", finished: false }, outcome: "cancelled" })],
  ["is left behind after it finished", true, finishes(READS[0], "completed", { provenance: "abandoned", abandoned: { reason: "not_claimed", finished: true } })],
])("a call that %s stands out of folded work: %p", (_, expected, settle) => {
  chatStory(given(), ...working(), settle, ...flush, model((current) => expect(standsOut(callOf(current, READS[0]))).toBe(expected)))
})

function Shown({ sessionId }: { sessionId: string }) {
  return useDensity(sessionId)
}

const shown = (sessionId: string) => renderToStaticMarkup(createElement(Shown, { sessionId }))

test("a density is kept per session in this browser, a child's conversation follows its parent's, and Auto keeps nothing", () => {
  setDensity(SESSION, "compact")

  expect([shown(SESSION), shown(CHILD), shown("other")]).toEqual(["compact", "compact", "auto"])
  expect(JSON.parse(localStorage.getItem(DENSITY_KEY)!)).toEqual({ [SESSION]: "compact" })

  setDensity(SESSION, "auto")

  expect(shown(SESSION)).toBe("auto")
  expect(JSON.parse(localStorage.getItem(DENSITY_KEY)!)).toEqual({})
})

/** What another tab of this browser does: it writes the store, and this tab hears a `storage` event. */
function otherTabChose(choices: Record<string, Density>) {
  localStorage.setItem(DENSITY_KEY, JSON.stringify(choices))
  window.dispatchEvent(new StorageEvent("storage", { key: DENSITY_KEY }))
}

test("a choice keeps what another tab chose for other sessions", () => {
  setDensity(SESSION, "compact")
  localStorage.setItem(DENSITY_KEY, JSON.stringify({ [SESSION]: "compact", [OTHER_TAB]: "expanded" }))

  setDensity(THIS_TAB, "expanded")

  expect(JSON.parse(localStorage.getItem(DENSITY_KEY)!)).toEqual({ [SESSION]: "compact", [OTHER_TAB]: "expanded", [THIS_TAB]: "expanded" })
  setDensity(THIS_TAB, "auto")
  setDensity(OTHER_TAB, "auto")
})

test("an open view follows a density another tab chooses", () => {
  const container = document.createElement("div")
  const root = createRoot(container)
  act(() => root.render(createElement(Shown, { sessionId: SESSION })))
  const before = container.textContent

  act(() => otherTabChose({ [SESSION]: "expanded" }))
  const after = container.textContent
  act(() => root.unmount())

  expect([before, after]).toEqual(["auto", "expanded"])
})
