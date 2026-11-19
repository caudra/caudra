import { afterEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen } from "@testing-library/react-native"

import type { TaskQueueChanged } from "@/acp/controls"
import { childStanding } from "@/chat/children/standing"
import { BACK_TO_MAIN, GUIDANCE_QUEUED, MOVE_TO_COMPOSER, STOP_CHILD } from "@/chat/children/words"
import type { QueuedGuidance, Subagent } from "@/chat/types"
import { GUIDANCE_RETURNED_TEXT } from "@/composer/task-lanes"
import { GUIDANCE_SENT, GUIDANCE_TAKEN, GUIDE_FEATURE, GUIDE_FIELD, REPLACE, REPLACE_CURRENT, REPLACEMENT_ACCEPTED, SEND_GUIDANCE } from "@/orchestration/model"
import { StoreContext, type AppState, type AppStore } from "@/store"
import { ChildSheet, GUIDE_UNSUPPORTED } from "~/chat/child-sheet"
import { openStore, SESSION, sessionWith } from "~/test/chat-session"

const CHILD: Subagent = { id: "child-1", label: "Fix the parser", state: "working", tokens: null, activity: null, error: null }
const SIBLING: Subagent = { ...CHILD, id: "child-2", label: "Update the docs" }
const GUIDANCE = "Check the lexer first"
const QUEUED: QueuedGuidance = { id: 1, text: GUIDANCE }

jest.mock("~/chat/message-list", () => ({ MessageList: () => null }))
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

async function renderSheet(store: AppStore, onClose = jest.fn()) {
  const view = await render(
    <StoreContext value={store}>
      <ChildSheet sessionId={SESSION} subagentId={CHILD.id} ready onClose={onClose} />
    </StoreContext>
  )
  return { view, onClose }
}

function withdrawn(ended: boolean): TaskQueueChanged {
  return { sessionId: SESSION, taskId: CHILD.id, revision: 1, delivery: "separate", items: [], withdrawn: [{ id: "g-1", text: GUIDANCE }], ...(ended && { ended }) }
}

async function guide(text: string, button: string) {
  await fireEvent.changeText(screen.getByLabelText(GUIDE_FIELD), text)
  await fireEvent.press(screen.getByRole("button", { name: button }))
}

test("the sheet shows the child, follows its conversation while open, and Back closes it", async () => {
  const store = storeWith()
  const { view, onClose } = await renderSheet(store)
  expect(screen.getByRole("header")).toHaveTextContent(CHILD.label)
  expect(screen.getByTestId("child-state")).toHaveTextContent(childStanding(CHILD, false, null).word)
  expect(store.getState().openChild).toHaveBeenLastCalledWith(SESSION, CHILD.id)
  await fireEvent.press(screen.getByRole("button", { name: BACK_TO_MAIN }))
  expect(onClose).toHaveBeenCalled()
  await view.unmount()
  expect(store.getState().openChild).toHaveBeenLastCalledWith(SESSION, null)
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
