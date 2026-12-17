import { afterEach, beforeAll, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen, within } from "@testing-library/react-native"
import { setStringAsync } from "expo-clipboard"
import { AppState, type AppStateStatus } from "react-native"

import { formatElapsed } from "@/chat/clock"
import { ConversationRunning } from "@/chat/streaming"
import { toolKey } from "@/chat/draft"
import { fixedTranscript, TranscriptContext } from "@/chat/transcript"
import { COPY_RESPONSE, formatCost, TURN_DETAILS, TURN_LABELS } from "@/chat/turn/facts"
import { NO_USAGE } from "@/chat/turns"
import type { ChatItem, ChatSession, ToolItem } from "@/chat/types"
import { PROCESSING_PROMPT } from "@/status/prefill-words"
import { StoreContext } from "@/store"
import { sessionOf } from "@/test/transcript"
import { ActivityLine } from "~/chat/activity"
import { Clock } from "~/chat/clock"
import { TimelineItem } from "~/chat/rows"
import { TurnFooter } from "~/chat/turn-footer"
import { openStore, promptItem, sessionWith } from "~/test/chat-session"

const STEP_MS = 1500
const MESSAGE_ID = "msg_01h455vb4pex5vsknk084sn02q"
const PROMPT = promptItem(MESSAGE_ID, "Fix the parser")
const REPLY: ChatItem = { type: "message", key: "reply", role: "agent", text: "Fixed.", model: "opus" }
const TOOK_MS = 3200
const COST = 0.42

let changed: ((status: AppStateStatus) => void) | null = null

jest.mock("react-native-safe-area-context", () => ({ useSafeAreaInsets: () => ({ top: 0, bottom: 0, left: 0, right: 0 }) }))
beforeAll(() => {
  jest.spyOn(AppState, "addEventListener").mockImplementation((_, heard) => {
    changed = heard as (status: AppStateStatus) => void
    return { remove: () => undefined }
  })
})
afterEach(() => {
  jest.useRealTimers()
  AppState.currentState = "active"
})

async function advance(ms: number) {
  await act(async () => jest.advanceTimersByTime(ms))
}

test("every clock on screen ticks from one timer, and stops while the app is in the background", async () => {
  jest.useFakeTimers()
  const timers = jest.spyOn(globalThis, "setInterval")
  const start = Date.now()
  await render(<><Clock since={start} testID="first" /><Clock since={start - STEP_MS} testID="second" /></>)
  expect(timers).toHaveBeenCalledTimes(1)
  await advance(STEP_MS)
  expect(screen.getByTestId("first")).toHaveTextContent(formatElapsed(STEP_MS), { exact: true })
  expect(screen.getByTestId("second")).toHaveTextContent(formatElapsed(2 * STEP_MS), { exact: true })
  AppState.currentState = "background"
  await act(async () => changed?.("background"))
  await advance(STEP_MS)
  expect(screen.getByTestId("first")).toHaveTextContent(formatElapsed(STEP_MS), { exact: true })
  AppState.currentState = "active"
  await act(async () => changed?.("active"))
  expect(screen.getByTestId("first")).toHaveTextContent(formatElapsed(2 * STEP_MS), { exact: true })
})

function shell(patch: Partial<ToolItem["call"]>): ToolItem {
  return {
    type: "tool", key: toolKey("call-1"), id: "call-1", early: null,
    call: { title: "cargo test", toolName: "shell", kind: "execute", wire: { status: "in_progress", stage: null }, execution: "running", provenance: "ordinary", content: [], rawInput: { command: "cargo test" }, rawOutput: undefined, subagentId: null, ...patch },
  }
}

async function renderRow(item: ChatItem, kind: "tool" | "thinking", running = false) {
  await render(
    <StoreContext value={openStore(sessionWith(), [])}>
      <TranscriptContext value={fixedTranscript(sessionOf([item]))}>
        <ConversationRunning value={running}>
          <TimelineItem row={{ kind, id: item.key, key: item.key, turn: "turn", size: kind, footer: null }} />
        </ConversationRunning>
      </TranscriptContext>
    </StoreContext>
  )
}

test("a running command's line counts up from its start", async () => {
  jest.useFakeTimers()
  await renderRow(shell({ startedAt: Date.now() }), "tool")
  await advance(STEP_MS)
  expect(screen.getByTestId("tool-clock-running")).toHaveTextContent(formatElapsed(STEP_MS), { exact: true })
})

test("a finished command's line says how long it took", async () => {
  await renderRow(shell({ execution: "succeeded", wire: { status: "completed", stage: null }, durationMs: TOOK_MS }), "tool")
  expect(screen.getByTestId("tool-clock")).toHaveTextContent(formatElapsed(TOOK_MS), { exact: true })
})

test("a live thought counts how long it has thought", async () => {
  jest.useFakeTimers()
  await renderRow({ type: "message", key: "thought", role: "thought", text: "Read the lexer." }, "thinking", true)
  await advance(STEP_MS)
  expect(screen.getByTestId("thought-clock")).toHaveTextContent(`· ${formatElapsed(STEP_MS)}`)
})

function endedTurn(): ChatSession {
  const session = sessionWith([PROMPT])
  const turn = session.turns.byId["turn-0"]!
  return {
    ...session,
    entities: { ...session.entities, [REPLY.key]: REPLY },
    turns: { ...session.turns, byId: { "turn-0": { ...turn, items: [REPLY.key], startedAt: 1000, endedAt: 1000 + TOOK_MS, usage: { ...NO_USAGE, inputTokens: 1200, outputTokens: 300, costUsd: COST, priced: 1, reports: 1 } } } },
  }
}

test("a turn's footer keeps duration and cost in details and copies the response", async () => {
  await render(
    <TranscriptContext value={fixedTranscript(endedTurn())}>
      <TurnFooter messageId={MESSAGE_ID} />
    </TranscriptContext>
  )
  expect(screen.getByTestId("turn-usage")).not.toHaveTextContent(formatElapsed(TOOK_MS), { exact: false })
  await fireEvent.press(screen.getByRole("button", { name: COPY_RESPONSE }))
  expect(setStringAsync).toHaveBeenLastCalledWith("Fixed.")
  await fireEvent.press(screen.getByRole("button", { name: `${TURN_DETAILS} · ${formatElapsed(TOOK_MS)}` }))
  expect(screen.getByTestId("turn-details")).toHaveTextContent(formatElapsed(TOOK_MS), { exact: false })
  expect(screen.getByText(TURN_LABELS.model)).toBeOnTheScreen()
  expect(screen.getByText("opus")).toBeOnTheScreen()
  expect(screen.getByText(formatCost(COST))).toBeOnTheScreen()
})

test("while the model reads the prompt, the activity line shows how far it has read", async () => {
  const session = sessionWith([PROMPT], { turn: { promptId: null }, prefill: { progress: { processed: 2000, total: 8000, cache: 1000 }, rate: { perSecond: null } as never, answered: false, stopping: false } })
  await render(
    <StoreContext value={openStore(session, [])}>
      <ActivityLine session={session} />
    </StoreContext>
  )
  expect(screen.getByRole("progressbar", { name: PROCESSING_PROMPT })).toBeOnTheScreen()
  expect(screen.queryByTestId("activity-text")).toBeNull()
})

test("the activity line announces what the turn does, never each tick of its clock", async () => {
  const base = sessionWith([PROMPT], { turn: { promptId: null } })
  const turn = { ...base.turns.byId["turn-0"]!, state: "running" as const, startedAt: Date.now() }
  const session = { ...base, turns: { ...base.turns, byId: { [turn.id]: turn } } }
  await render(
    <StoreContext value={openStore(session, [])}>
      <ActivityLine session={session} />
    </StoreContext>
  )
  const status = screen.getByTestId("activity-status")
  expect(status).toHaveProp("accessibilityLiveRegion", "polite")
  expect(within(status).getByTestId("activity-text")).toBeOnTheScreen()
  expect(within(status).queryByTestId("activity-clock")).toBeNull()
  expect(screen.getByTestId("activity")).not.toHaveProp("accessibilityLiveRegion")
  expect(screen.getByTestId("activity-clock")).toBeOnTheScreen()
})
