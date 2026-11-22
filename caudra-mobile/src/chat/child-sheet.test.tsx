import { afterEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen, within } from "@testing-library/react-native"

import type { TaskQueueChanged } from "@/acp/controls"
import { applyLive, newConversation } from "@/chat/children/reconcile"
import { childStanding } from "@/chat/children/standing"
import { BACK_TO_MAIN, BACKGROUND_CHILD, BACKGROUND_FAILED, BACKGROUNDING_CHILD, BACKGROUND_WHILE_STOPPING, CHILD_STATES, GUIDANCE_QUEUED, MOVE_TO_COMPOSER, notRunningText, STOP_CHILD, TASK_CONTROLS, thinkingText, tokensText, toolCountText } from "@/chat/children/words"
import { formatElapsed } from "@/chat/clock"
import { NO_PREFILL } from "@/chat/prefill"
import { panelTitle, TODO_TOOL } from "@/chat/todos/model"
import { formatCost } from "@/chat/turn/facts"
import type { QueuedGuidance, Subagent } from "@/chat/types"
import { GUIDANCE_RETURNED_TEXT } from "@/composer/task-lanes"
import { BACKGROUND_FEATURE, GUIDANCE_SENT, GUIDANCE_TAKEN, GUIDE_FEATURE, GUIDE_FIELD, REPLACE, REPLACE_CURRENT, REPLACEMENT_ACCEPTED, runKey, SEND_GUIDANCE, type Task } from "@/orchestration/model"
import { prefillText, PROCESSING_PROMPT } from "@/status/prefill-words"
import { StoreContext, type AppState, type AppStore } from "@/store"
import { ChildSheet, GUIDE_UNSUPPORTED } from "~/chat/child-sheet"
import { OpenSheet, type ChatSheet } from "~/chat/sheets"
import { openStore, SESSION, sessionWith } from "~/test/chat-session"

const CHILD: Subagent = { id: "child-1", label: "Fix the parser", state: "working", tokens: null, activity: null, error: null }
const SIBLING: Subagent = { ...CHILD, id: "child-2", label: "Update the docs" }
const GUIDANCE = "Check the lexer first"
const QUEUED: QueuedGuidance = { id: 1, text: GUIDANCE }
const MOVE_REFUSED = "Only a running agent can move."

jest.mock("@legendapp/list/react-native", () => ({ LegendList: require("react-native").FlatList }))
jest.mock("react-native-safe-area-context", () => ({ useSafeAreaInsets: () => ({ top: 0, bottom: 0, left: 0, right: 0 }) }))
afterEach(() => { jest.clearAllMocks() })

function storeWith(features = [GUIDE_FEATURE], child = CHILD): AppStore {
  const store = openStore(sessionWith([], { subagents: [child, SIBLING] }), features)
  store.setState({ openChild: jest.fn<AppState["openChild"]>() })
  return store
}

async function setChild(store: AppStore, child: Subagent) {
  const session = store.getState().sessions[SESSION]!
  await act(async () => store.setState({ sessions: { [SESSION]: { ...session, subagents: [child, SIBLING] } } }))
}

async function renderSheet(store: AppStore, onClose = jest.fn(), subagentId = CHILD.id) {
  const openSheet = jest.fn<(sheet: ChatSheet) => void>()
  const view = await render(
    <StoreContext value={store}>
      <OpenSheet value={openSheet}>
        <ChildSheet sessionId={SESSION} subagentId={subagentId} ready onClose={onClose} />
      </OpenSheet>
    </StoreContext>
  )
  return { view, onClose, openSheet }
}

async function moreControls() {
  await fireEvent.press(screen.getByRole("button", { name: TASK_CONTROLS }))
}

function withdrawn(ended: boolean): TaskQueueChanged {
  return { sessionId: SESSION, taskId: CHILD.id, revision: 1, delivery: "separate", items: [], withdrawn: [{ id: "g-1", text: GUIDANCE }], ...(ended && { ended }) }
}

async function guide(text: string, button: string) {
  await fireEvent.changeText(screen.getByLabelText(GUIDE_FIELD), text)
  if (button !== SEND_GUIDANCE) await moreControls()
  await fireEvent.press(screen.getByRole("button", { name: button }))
}

test("the sheet shows the child, follows its conversation while open, and Back closes it", async () => {
  const store = storeWith()
  const { view, onClose } = await renderSheet(store)
  expect(screen.getByRole("header")).toHaveTextContent(CHILD.label)
  expect(screen.getByTestId("child-state")).toHaveTextContent(childStanding(CHILD, false, null).word)
  expect(store.getState().openChild).toHaveBeenLastCalledWith(SESSION, CHILD.id, undefined)
  await fireEvent.press(screen.getByRole("button", { name: BACK_TO_MAIN }))
  expect(onClose).toHaveBeenCalled()
  await view.unmount()
  expect(store.getState().openChild).toHaveBeenLastCalledWith(SESSION, null)
})

test("a past run of a task follows its own invocation, not the task's newest", async () => {
  const task: Task = {
    kind: "agent", owner: null, task_id: "task-old", invocation_id: "inv-old", call_id: "call-old", root_call_id: "call-old", label: "Fix the parser before", state: "completed",
    background: true, mode: "build", generation: 1, created_at: 1, updated_at: 2, result_truncated: false, reports_truncated: false,
  }
  const run = { taskId: task.task_id, invocationId: task.invocation_id }
  const store = storeWith()
  await render(
    <StoreContext value={store}>
      <ChildSheet sessionId={SESSION} subagentId={runKey(run)} task={task} ready onClose={jest.fn()} />
    </StoreContext>
  )
  expect(screen.getByRole("header")).toHaveTextContent(task.label)
  expect(store.getState().openChild).toHaveBeenLastCalledWith(SESSION, runKey(run), run)
})

test("guidance goes to this child alone, waits while queued, and says when the child took it", async () => {
  const store = storeWith()
  const guideTask = jest.fn<AppState["guideTask"]>(async () => ({ taskId: CHILD.id, state: "running", guidance: "queued" }))
  store.setState({ guideTask })
  await renderSheet(store)
  await guide(GUIDANCE, SEND_GUIDANCE)
  expect(guideTask).toHaveBeenCalledWith(SESSION, CHILD.id, GUIDANCE, false)
  expect(screen.getByTestId("guide-status")).toHaveTextContent(GUIDANCE_SENT)

  await setChild(store, { ...CHILD, queuedGuidance: [QUEUED] })
  expect(screen.getByLabelText(`${GUIDANCE_QUEUED}: ${GUIDANCE}`)).toBeOnTheScreen()
  expect(screen.getByTestId("guide-status")).toHaveTextContent(GUIDANCE_SENT)

  await setChild(store, CHILD)
  expect(screen.queryByTestId("child-waiting")).toBeNull()
  expect(screen.getByTestId("guide-status")).toHaveTextContent(GUIDANCE_TAKEN)
})

test("Replace asks first, then replaces the child's turn", async () => {
  const store = storeWith()
  const guideTask = jest.fn<AppState["guideTask"]>(async () => ({ taskId: CHILD.id, state: "running", guidance: "replacing" }))
  store.setState({ guideTask })
  await renderSheet(store)
  await guide(GUIDANCE, REPLACE)
  expect(guideTask).not.toHaveBeenCalled()
  await fireEvent.press(screen.getByRole("button", { name: REPLACE_CURRENT }))
  expect(guideTask).toHaveBeenCalledWith(SESSION, CHILD.id, GUIDANCE, true)
  expect(screen.getByTestId("guide-status")).toHaveTextContent(REPLACEMENT_ACCEPTED)
})

test("a session that cannot guide says why and keeps Stop", async () => {
  const store = storeWith([])
  const stopChild = jest.fn<AppState["stopChild"]>(async () => {})
  store.setState({ stopChild })
  await renderSheet(store)
  expect(screen.getByText(GUIDE_UNSUPPORTED)).toBeOnTheScreen()
  expect(screen.getByRole("button", { name: SEND_GUIDANCE })).toBeDisabled()
  expect(screen.queryByRole("button", { name: STOP_CHILD })).toBeNull()
  await moreControls()
  await fireEvent.press(screen.getByRole("button", { name: STOP_CHILD }))
  expect(stopChild).toHaveBeenCalledWith(SESSION, CHILD.id, "subagent")
})

test("guidance a child gives back while it runs returns to the guide field", async () => {
  const store = storeWith()
  await renderSheet(store)
  await act(async () => store.getState().receiveTaskQueue(withdrawn(false)))
  expect(screen.getByLabelText(GUIDE_FIELD)).toHaveDisplayValue(GUIDANCE)
  expect(screen.getByTestId("guidance-returned")).toHaveTextContent(GUIDANCE_RETURNED_TEXT)
  expect(store.getState().returnedGuidance[SESSION]).toBeUndefined()
})

test("guidance an ended child gives back before its end arrives stays for the message box", async () => {
  const store = storeWith()
  await renderSheet(store)
  await act(async () => store.getState().receiveTaskQueue(withdrawn(true)))
  expect(screen.getByLabelText(GUIDE_FIELD)).toHaveDisplayValue("")
  expect(screen.getByTestId("unread-guidance")).toHaveTextContent(GUIDANCE, { exact: false })

  await setChild(store, { ...CHILD, state: "completed" })
  await fireEvent.press(screen.getByRole("button", { name: MOVE_TO_COMPOSER }))
  expect(store.getState().drafts[SESSION]?.text).toBe(GUIDANCE)
  expect(screen.queryByTestId("unread-guidance")).toBeNull()
})

test("a finished child takes no guidance", async () => {
  await renderSheet(storeWith([GUIDE_FEATURE], { ...CHILD, state: "completed" }))
  expect(screen.queryByLabelText(GUIDE_FIELD)).toBeNull()
})

test("the todo chip opens this child's list and leaves guidance intact on return", async () => {
  const store = storeWith()
  const items = [{ content: "Read the lexer", status: "completed", priority: "medium" }, { content: "Fix the parser", status: "in_progress", priority: "high" }] as const
  const conversation = applyLive(newConversation(CHILD.id, CHILD.id, null, false), {
    type: "update", update: { sessionUpdate: "tool_call", toolCallId: "todos", title: TODO_TOOL, status: "completed", _meta: { caudra: { toolName: TODO_TOOL, output: { TodoList: items } } } },
  }, 0)
  const parent = store.getState().sessions[SESSION]!
  store.setState({ sessions: { [SESSION]: { ...parent, plan: [{ content: "Parent task", status: "pending", priority: "low" }], childConversations: { [CHILD.id]: conversation } } } })
  await renderSheet(store)
  await fireEvent.changeText(screen.getByLabelText(GUIDE_FIELD), GUIDANCE)
  const chip = screen.getByRole("button", { name: panelTitle(items, CHILD.label) })
  await fireEvent.press(chip)
  expect(chip).toBeSelected()
  const list = within(screen.getByTestId("todo-sheet"))
  expect(list.getByRole("header")).toHaveTextContent(panelTitle(items, CHILD.label))
  expect(list.getByLabelText("Done: Read the lexer")).toBeOnTheScreen()
  expect(list.getByLabelText("In progress: Fix the parser")).toBeOnTheScreen()
  expect(list.queryByText("Parent task")).toBeNull()
  await fireEvent.press(list.getByRole("button", { name: "Close" }))
  expect(chip).not.toBeSelected()
  expect(screen.getByLabelText(GUIDE_FIELD)).toHaveDisplayValue(GUIDANCE)
})

test("a child with no list reads each earlier page once until the start without showing the parent plan", async () => {
  const store = storeWith()
  const held = newConversation(CHILD.id, CHILD.id, null, true)
  const page = { start: 20, end: 40, updates: [] }
  const conversation = { ...held, history: { ...held.history, pages: [page] } }
  const readEarlier = jest.fn<AppState["readEarlier"]>()
  const parent = store.getState().sessions[SESSION]!
  store.setState({ readEarlier, sessions: { [SESSION]: { ...parent, plan: [{ content: "Parent task", status: "pending", priority: "low" }], childConversations: { [CHILD.id]: conversation } } } })
  await renderSheet(store)
  expect(readEarlier).toHaveBeenCalledWith(SESSION, CHILD.id)
  expect(screen.queryByTestId("child-todo-chip")).toBeNull()
  await setChild(store, { ...CHILD, tokens: 500 })
  expect(readEarlier).toHaveBeenCalledTimes(1)
  async function prepend(start: number, end: number) {
    const session = store.getState().sessions[SESSION]!
    const { history } = session.childConversations[CHILD.id]
    const earlier = { ...held, history: { ...history, pages: [{ start, end, updates: [] }, ...history.pages] } }
    await act(async () => store.setState({ sessions: { [SESSION]: { ...session, childConversations: { [CHILD.id]: earlier } } } }))
  }
  await prepend(10, 20)
  expect(readEarlier.mock.calls).toEqual([[SESSION, CHILD.id], [SESSION, CHILD.id]])
  await prepend(0, 10)
  expect(readEarlier).toHaveBeenCalledTimes(2)
})

test("facts follow the child, use its live usage and show final elapsed time only when finished", async () => {
  const child = { ...CHILD, model: "scripted/scripted", thinking: "high", toolCalls: 2, durationMs: 3400 }
  const store = storeWith([], child)
  const held = newConversation(CHILD.id, CHILD.id, null, false)
  const conversation = { ...held, live: { ...held.live, totals: { ...held.live.totals, inputTokens: 450, outputTokens: 50, priced: 1, costUsd: 0.04 } } }
  const progress = { processed: 40, total: 100, cache: 15 }
  const prefill = { ...NO_PREFILL, progress, rate: { baseline: null, perSecond: 20 } }
  store.setState({ sessions: { [SESSION]: { ...store.getState().sessions[SESSION]!, childConversations: { [CHILD.id]: conversation }, childPrefill: { [CHILD.id]: prefill } } } })
  await renderSheet(store)
  for (const fact of [child.model, thinkingText(child.thinking), toolCountText(child.toolCalls), tokensText(500), formatCost(0.04)]) expect(screen.getByText(fact)).toBeOnTheScreen()
  expect(screen.queryByText(formatElapsed(child.durationMs))).toBeNull()
  expect(screen.getByRole("progressbar", { name: PROCESSING_PROMPT })).toHaveAccessibilityValue({ now: 40, text: prefillText(progress) })
  expect(screen.getByText(/20 tok\/s/)).toBeOnTheScreen()
  await setChild(store, { ...child, state: "completed" })
  expect(screen.getByText(formatElapsed(child.durationMs))).toBeOnTheScreen()
  expect(screen.queryByRole("progressbar")).toBeNull()
})

test("a working child shows a bare clock that advances from its start", async () => {
  const startedAt = 1000
  const elapsed = 12000
  const tick = 1000
  jest.useFakeTimers({ now: startedAt + elapsed })
  try {
    const { view } = await renderSheet(storeWith([], { ...CHILD, startedAt }))
    const clock = screen.getByTestId("child-clock")
    expect(clock).toHaveTextContent(formatElapsed(elapsed), { exact: true })
    expect(screen.queryByTestId("activity-clock")).toBeNull()
    await act(async () => { jest.advanceTimersByTime(tick) })
    expect(clock).toHaveTextContent(formatElapsed(elapsed + tick), { exact: true })
    await view.unmount()
  } finally {
    jest.useRealTimers()
  }
})

test("moving targets only this child, shows the answer, and cannot be repeated while pending", async () => {
  const store = storeWith([BACKGROUND_FEATURE])
  const pending = Promise.withResolvers<Awaited<ReturnType<AppState["backgroundChild"]>>>()
  const backgroundChild = jest.fn<AppState["backgroundChild"]>(() => {
    const session = store.getState().sessions[SESSION]!
    store.setState({ sessions: { [SESSION]: { ...session, subagents: [{ ...CHILD, backgrounding: true }, SIBLING] } } })
    return pending.promise
  })
  store.setState({ backgroundChild })
  await renderSheet(store)
  await moreControls()
  await fireEvent.press(screen.getByRole("button", { name: BACKGROUND_CHILD }))
  const moving = screen.getByRole("button", { name: BACKGROUNDING_CHILD })
  expect(moving).toBeDisabled()
  await fireEvent.press(moving)
  expect(backgroundChild.mock.calls).toEqual([[SESSION, CHILD.id]])
  await act(async () => pending.resolve({ outcome: "cancelling" }))
  expect(screen.getByRole("alert")).toHaveTextContent(BACKGROUND_WHILE_STOPPING)
  for (const patch of [{ background: true }, { stopping: true }] as const) {
    await setChild(store, { ...CHILD, ...patch })
    expect(screen.queryByRole("button", { name: BACKGROUND_CHILD })).toBeNull()
  }
})

test.each<[string, AppState["backgroundChild"], string]>([
  ["a server refusal", () => Promise.reject(new Error(MOVE_REFUSED)), MOVE_REFUSED],
  ["a failure without a message", () => Promise.reject(null), BACKGROUND_FAILED],
  ["a child that finished", async () => ({ outcome: "not_running", status: "succeeded" }), notRunningText(CHILD_STATES.completed)],
])("the sheet explains %s when moving a child", async (_reason, backgroundChild, expected) => {
  const store = storeWith([BACKGROUND_FEATURE])
  store.setState({ backgroundChild })
  await renderSheet(store)
  await moreControls()
  await fireEvent.press(screen.getByRole("button", { name: BACKGROUND_CHILD }))
  expect(screen.getByRole("alert")).toHaveTextContent(expected)
})

test("a session without the background feature offers guidance but no move", async () => {
  await renderSheet(storeWith())
  expect(screen.getByLabelText(GUIDE_FIELD)).toBeEnabled()
  await moreControls()
  expect(screen.queryByRole("button", { name: BACKGROUND_CHILD })).toBeNull()
})

test("a nested child names the children above it, and each opens its own conversation", async () => {
  const nested: Subagent = { ...CHILD, id: "child-3", label: "Read the grammar", parentSessionId: `${SESSION}/${CHILD.id}` }
  const store = openStore(sessionWith([], { subagents: [CHILD, SIBLING, nested] }), [GUIDE_FEATURE])
  store.setState({ openChild: jest.fn<AppState["openChild"]>() })
  const { openSheet } = await renderSheet(store, jest.fn(), nested.id)
  expect(screen.getByRole("header")).toHaveTextContent(nested.label)
  expect(screen.queryByTestId(`child-step-${SIBLING.id}`)).toBeNull()
  await fireEvent.press(screen.getByTestId(`child-step-${CHILD.id}`))
  expect(openSheet).toHaveBeenCalledWith({ kind: "child", subagentId: CHILD.id })
})
