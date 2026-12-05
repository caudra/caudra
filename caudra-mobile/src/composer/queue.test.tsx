import { afterEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen } from "@testing-library/react-native"

import { QUEUE_CONTENT_FEATURE, QUEUE_REPLACE_FEATURE, QUEUE_SEND_FEATURE, type OwnerQueue, type OwnerQueueItem } from "@/acp/controls"
import { ACTION_LABELS, COMPACT_TEXT, DISMISS_LABEL, MOVE_CHAIN_LIMIT, MOVES_WAIT_TEXT, queuedText, ROW_MENU_LABEL, sectionHeading, STOP_WORK_LABEL, WAITS_FOR_WORK_TEXT, type QueueMove } from "@/composer/lanes"
import { EMPTY_DRAFT } from "@/composer/draft"
import { controlsOf, noticeOf, StoreContext, type AppState, type AppStore } from "@/store"
import { PromptQueue } from "~/composer/queue"
import { openStore, SESSION, sessionWith } from "~/test/chat-session"
import { doubleTap } from "~/test/double-tap"

const GUIDANCE: OwnerQueueItem = { id: 1, messageId: null, lane: "steer", controller: null, summary: "Check the parser first", editing: false }
const NEXT: OwnerQueueItem = { ...GUIDANCE, id: 2, lane: "queue", summary: "Then run the suite" }
const LATER: OwnerQueueItem = { ...NEXT, id: 3, summary: "Then open a pull request" }
const HELD: OwnerQueueItem = { ...NEXT, id: 4, lane: "held", summary: "Held until reconnect" }
const SUBMITTED: OwnerQueueItem = { ...NEXT, id: 5, lane: "submitted", summary: "Already sent" }
const QUEUE: OwnerQueue = { revision: 1, delivery: "separate", items: [GUIDANCE, NEXT, LATER, HELD] }
const REFUSED = "The owner already started that prompt."

afterEach(() => { jest.clearAllMocks() })

function storeWith(queue: OwnerQueue | null, moves = 0): AppStore {
  const queueMoves = Array.from({ length: moves }, () => ({ move: { kind: "step" as const, id: NEXT.id, up: true }, sent: null }))
  return openStore(sessionWith(), [], { queue, queueMoves })
}

async function renderQueue(store: AppStore, open = true) {
  await render(
    <StoreContext value={store}>
      <PromptQueue sessionId={SESSION} />
    </StoreContext>
  )
  const summary = screen.queryByTestId("queue-summary")
  if (open && summary) await fireEvent.press(summary)
}

async function openMenu(index: number) {
  await fireEvent.press(screen.getAllByRole("button", { name: ROW_MENU_LABEL })[index]!)
}

test("a waiting compaction explains why prompts cannot move past it", async () => {
  await renderQueue(storeWith({ ...QUEUE, items: [{ ...NEXT, lane: "compact", summary: "/compact" }] }))
  expect(screen.getByTestId("queue-next")).toHaveTextContent(COMPACT_TEXT, { exact: false })
})

test("a queue of already submitted prompts shows nothing", async () => {
  await renderQueue(storeWith({ ...QUEUE, items: [SUBMITTED] }))
  expect(screen.queryByTestId("queue")).toBeNull()
})

test("waiting prompts show by lane with their counts, including held prompts", async () => {
  await renderQueue(storeWith({ ...QUEUE, items: [...QUEUE.items, SUBMITTED] }))
  expect(screen.getByText(queuedText(4))).toBeOnTheScreen()
  expect(screen.getByTestId("queue-guide")).toHaveTextContent(sectionHeading("guide", 1), { exact: false })
  expect(screen.getByTestId("queue-next")).toHaveTextContent(sectionHeading("next", 2), { exact: false })
  expect(screen.getByTestId("queue-held")).toHaveTextContent(HELD.summary, { exact: false })
})

test("the queue folds to its count until opened, and stays open while a prompt is edited", async () => {
  const store = storeWith(QUEUE)
  await renderQueue(store, false)
  expect(screen.getByText(queuedText(4))).toBeOnTheScreen()
  expect(screen.queryByTestId("queued-prompt")).toBeNull()
  await fireEvent.press(screen.getByTestId("queue-summary"))
  expect(screen.getAllByTestId("queued-prompt")).toHaveLength(4)
  await fireEvent.press(screen.getByTestId("queue-summary"))
  expect(screen.queryByTestId("queued-prompt")).toBeNull()
  await act(() => store.getState().patchControls(SESSION, { queueEdit: { id: NEXT.id, messageId: null, stash: EMPTY_DRAFT } }))
  expect(screen.getAllByTestId("queued-prompt")).toHaveLength(4)
})

test("unadvertised Send now, Replace and rich Edit stay out of the menu", async () => {
  await renderQueue(storeWith(QUEUE))
  await openMenu(1)
  for (const id of ["queued-edit", "queued-replace", "queued-send"]) expect(screen.queryByTestId(id)).toBeNull()
  await openMenu(3)
  expect(screen.queryByTestId("queued-send")).toBeNull()
})

test.each([
  ["send", HELD, QUEUE_SEND_FEATURE, { kind: "send", id: HELD.id }],
  ["replace", NEXT, QUEUE_REPLACE_FEATURE, { kind: "admission", id: NEXT.id, admission: "interrupt" }],
] as const)("a double tap on %s changes the owner's entry once", async (action, item, feature, change) => {
  const store = openStore(sessionWith(), [feature], { queue: { ...QUEUE, items: [item] } })
  const changeOwnerQueue = jest.fn<AppState["changeOwnerQueue"]>(async () => true)
  store.setState({ changeOwnerQueue })
  await renderQueue(store)
  await openMenu(0)
  const button = screen.getByRole("button", { name: ACTION_LABELS[action] })
  await doubleTap(button)
  expect(changeOwnerQueue.mock.calls).toEqual([[SESSION, change]])
})

test("rich Edit requires content support and a ready session", async () => {
  const store = openStore(sessionWith(), [], { queue: { ...QUEUE, items: [{ ...NEXT, attachments: { images: 1, mentions: 0, documents: 0, commits: 0 } }] } })
  await renderQueue(store)
  await openMenu(0)
  expect(screen.queryByTestId("queued-edit")).toBeNull()
  await act(() => store.getState().patchControls(SESSION, { features: [QUEUE_CONTENT_FEATURE] }))
  expect(screen.getByTestId("queued-edit")).toBeOnTheScreen()
  await act(() => store.setState({ chatConnection: "reconnecting" }))
  expect(screen.queryByTestId("queued-edit")).toBeNull()
})

test.each(["plan", "build"])("a queued Plan prompt follows the selected %s mode, not just the owner's capabilities", async (selected) => {
  const configOptions = [{ id: "mode", type: "select" as const, name: "Mode", options: [], currentValue: selected }]
  const items = [NEXT, HELD].map((item) => ({ ...item, mode: "plan" as const }))
  const store = openStore(sessionWith([], { configOptions, inForce: "build" }), [QUEUE_REPLACE_FEATURE, QUEUE_SEND_FEATURE], { queue: { ...QUEUE, items } })
  await renderQueue(store)
  await openMenu(0)
  if (selected === "plan") {
    expect(screen.getByTestId("queue-next")).toHaveTextContent(WAITS_FOR_WORK_TEXT, { exact: false })
    expect(screen.getByTestId("queued-replace")).toHaveAccessibleName(STOP_WORK_LABEL)
  } else expect(screen.queryByTestId("queued-replace")).toBeNull()
  await openMenu(1)
  if (selected === "plan") expect(screen.getByTestId("queued-send")).toBeOnTheScreen()
  else expect(screen.queryByTestId("queued-send")).toBeNull()
})

test.each<[string, number, string, QueueMove]>([
  ["guidance", 0, ACTION_LABELS.next, { kind: "lane", id: GUIDANCE.id, admission: "queue", from: "steer" }],
  ["a prompt up next", 1, ACTION_LABELS.guide, { kind: "lane", id: NEXT.id, admission: "steer", from: "queue" }],
  ["a later prompt", 2, ACTION_LABELS.up, { kind: "step", id: LATER.id, up: true }],
])("%s moves where the menu says", async (_, index, label, move) => {
  const store = storeWith(QUEUE)
  const moveQueued = jest.fn<AppState["moveQueued"]>(async () => true)
  store.setState({ moveQueued })
  await renderQueue(store)
  await openMenu(index)
  await fireEvent.press(screen.getByRole("button", { name: label }))
  expect(moveQueued).toHaveBeenCalledWith(SESSION, move)
})

test("Delete takes the prompt out of the queue", async () => {
  const store = storeWith(QUEUE)
  const changeOwnerQueue = jest.fn<AppState["changeOwnerQueue"]>(async () => true)
  store.setState({ changeOwnerQueue })
  await renderQueue(store)
  await openMenu(1)
  await fireEvent.press(screen.getByRole("button", { name: ACTION_LABELS.delete }))
  expect(changeOwnerQueue).toHaveBeenCalledWith(SESSION, { kind: "remove", id: NEXT.id })
})

test("a move while too many wait asks to wait for them", async () => {
  const store = storeWith(QUEUE, MOVE_CHAIN_LIMIT)
  const moveQueued = jest.fn<AppState["moveQueued"]>(async () => true)
  store.setState({ moveQueued })
  await renderQueue(store)
  await openMenu(0)
  await fireEvent.press(screen.getByRole("button", { name: ACTION_LABELS.next }))
  expect(moveQueued).not.toHaveBeenCalled()
  expect(screen.getByTestId("queue-notice")).toHaveTextContent(MOVES_WAIT_TEXT)
})

test("a refused delete says why after the last prompt left, until dismissed", async () => {
  const store = storeWith({ ...QUEUE, items: [NEXT] })
  store.setState({
    changeOwnerQueue: async () => {
      store.getState().patchControls(SESSION, { queue: { ...QUEUE, items: [] }, queueNotice: noticeOf(REFUSED) })
      return false
    },
  })
  await renderQueue(store)
  await openMenu(0)
  await fireEvent.press(screen.getByRole("button", { name: ACTION_LABELS.delete }))
  expect(screen.queryByTestId("queued-prompt")).toBeNull()
  expect(screen.getByTestId("queue-notice")).toHaveTextContent(REFUSED)
  await fireEvent.press(screen.getByRole("button", { name: DISMISS_LABEL }))
  expect(controlsOf(store.getState(), SESSION).queueNotice).toBeNull()
  expect(screen.queryByTestId("queue")).toBeNull()
})
