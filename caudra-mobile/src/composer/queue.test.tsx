import { afterEach, expect, jest, test } from "@jest/globals"
import { fireEvent, render, screen } from "@testing-library/react-native"

import type { OwnerQueue, OwnerQueueItem } from "@/acp/controls"
import { ACTION_LABELS, DISMISS_LABEL, MOVE_CHAIN_LIMIT, MOVES_WAIT_TEXT, queuedText, ROW_MENU_LABEL, sectionHeading, type QueueMove } from "@/composer/lanes"
import { controlsOf, noticeOf, StoreContext, type AppState, type AppStore } from "@/store"
import { PromptQueue } from "~/composer/queue"
import { openStore, SESSION, sessionWith } from "~/test/chat-session"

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

async function renderQueue(store: AppStore) {
  await render(
    <StoreContext value={store}>
      <PromptQueue sessionId={SESSION} />
    </StoreContext>
  )
}

async function openMenu(index: number) {
  await fireEvent.press(screen.getAllByRole("button", { name: ROW_MENU_LABEL })[index]!)
}

test.each([
  ["held prompts", [HELD]],
  ["a prompt already sent", [SUBMITTED]],
])("a queue of only %s shows nothing", async (_, items) => {
  await renderQueue(storeWith({ ...QUEUE, items }))
  expect(screen.queryByTestId("queue")).toBeNull()
})

test("waiting prompts show by lane with their counts, and held ones stay out", async () => {
  await renderQueue(storeWith({ ...QUEUE, items: [...QUEUE.items, SUBMITTED] }))
  expect(screen.getByText(queuedText(3))).toBeOnTheScreen()
  expect(screen.getByTestId("queue-guide")).toHaveTextContent(sectionHeading("guide", 1), { exact: false })
  expect(screen.getByTestId("queue-next")).toHaveTextContent(sectionHeading("next", 2), { exact: false })
  expect(screen.queryByText(HELD.summary)).toBeNull()
})

test("a prompt's menu offers only the phone's moves", async () => {
  await renderQueue(storeWith(QUEUE))
  await openMenu(1)
  expect(screen.getAllByTestId(/^queued-(up|down|guide|next|delete)$/).map((button) => button.props.testID)).toEqual(["queued-down", "queued-guide", "queued-delete"])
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
