import type { PlanEntry } from "@agentclientprotocol/sdk"
import { afterEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen } from "@testing-library/react-native"

import { FORK_FEATURE, RETRY_FEATURE, REWIND_FEATURE } from "@/acp/composer"
import { AUTOMATION_FEATURE, NO_RUNTIME, RETRY_NOW_FEATURE, REVERT_AT_FEATURE, REVERT_FEATURE, UNREVERT_FEATURE } from "@/acp/controls"
import { panelTitle } from "@/chat/todos/model"
import { RETRY_NOW_LABEL, RETRYING_NOW_TEXT, retryWaitText, UNDO_REVERT_LABEL } from "@/controls/model"
import { FULL_SCREEN } from "@/navigation/full-screen"
import { LIST_FEATURE, TASKS_LABEL } from "@/orchestration/model"
import type { ListedSession } from "@/sessions/api"
import { RENAME_SESSION, SAVE_LABEL, SESSION_RENAMED, SESSION_TITLE_LABEL } from "@/sessions/rename"
import { StoreContext, type AppState, type AppStore } from "@/store"
import { ActivityLine } from "~/chat/activity"
import { SessionControlsSheet } from "~/chat/session-controls"
import { openStore, promptItem, SESSION, sessionWith } from "~/test/chat-session"
import { doubleTap } from "~/test/double-tap"

const FIRST = promptItem("msg_01h455vb4pex5vsknk084sn02q", "Find the failing test")
const LAST = promptItem("msg_01h455vb4pex5vsknk084sn02r", "Fix it")
const TODOS: PlanEntry[] = [{ content: "Read the log", status: "completed", priority: "medium" }, { content: "Patch the parser", status: "in_progress", priority: "medium" }]
const LISTED: ListedSession = { id: SESSION, cwd: "/repo", title: "Flaky test", name: "Flaky test" }
const NEW_TITLE = "Parser fix"
const RETRY = { attempt: 2, delayMs: 1200, message: "rate limited" }
const UNDONE = "Revert undone."
const UNDO_FEATURES = [REVERT_FEATURE, REVERT_AT_FEATURE, UNREVERT_FEATURE]
const SECTIONS = ["open-todos", "open-background", "controls-prompts", "undo-revert"]

jest.mock("react-native-safe-area-context", () => ({ useSafeAreaInsets: () => ({ top: 0, bottom: 0, left: 0, right: 0 }) }))
jest.mock("expo-router", () => ({ router: { push: jest.fn() }, useIsFocused: () => true }))
jest.mock("expo-secure-store", () => ({ getItem: () => null }))
afterEach(() => { jest.clearAllMocks() })

const onClose = jest.fn()
const onFullScreen = jest.fn()

async function renderSheet(store: AppStore) {
  const open = jest.fn()
  await render(
    <StoreContext value={store}>
      <SessionControlsSheet sessionId={SESSION} open={open} onClose={onClose} onFullScreen={onFullScreen} />
    </StoreContext>
  )
  return open
}

test("a session that lists no controls and keeps no todos shows none of them", async () => {
  await renderSheet(openStore(sessionWith([FIRST, LAST]), []))
  for (const section of SECTIONS) expect(screen.queryByTestId(section)).toBeNull()
})

test.each(["Controls", "activity"])("%s offers Retry now only during a supported provider wait", async (surface) => {
  const session = sessionWith()
  const store = openStore(session, [], { runtime: { ...NO_RUNTIME, retry: RETRY } })
  const retryNow = jest.fn<AppState["retryNow"]>(async () => {})
  store.setState({ retryNow })
  if (surface === "Controls") await renderSheet(store)
  else await render(<StoreContext value={store}><ActivityLine session={session} /></StoreContext>)
  const button = () => screen.queryByRole("button", { name: RETRY_NOW_LABEL })
  expect(button()).toBeNull()
  await act(() => store.getState().patchControls(SESSION, { features: [RETRY_NOW_FEATURE] }))
  expect(screen.getByText(retryWaitText(RETRY))).toBeOnTheScreen()
  await act(() => store.setState({ chatConnection: "reconnecting" }))
  expect(button()).toBeDisabled()
  await act(() => store.setState({ chatConnection: "open" }))
  const retry = button()!
  await doubleTap(retry)
  expect(retryNow.mock.calls).toEqual([[SESSION]])
  expect(screen.getByText(RETRYING_NOW_TEXT)).toBeOnTheScreen()
  await act(() => store.getState().patchControls(SESSION, { runtime: NO_RUNTIME }))
  expect(button()).toBeNull()
})

test("each control opens its own sheet, and the prompts list latest first", async () => {
  const open = await renderSheet(openStore(sessionWith([FIRST, LAST], { plan: TODOS }), [REWIND_FEATURE, RETRY_FEATURE, FORK_FEATURE, LIST_FEATURE]))
  expect(screen.getAllByTestId(/^open-prompt-/).map((row) => row.props.testID)).toEqual([`open-prompt-${LAST.key}`, `open-prompt-${FIRST.key}`])

  await fireEvent.press(screen.getByRole("button", { name: panelTitle(TODOS, null) }))
  await fireEvent.press(screen.getByRole("button", { name: TASKS_LABEL }))
  await fireEvent.press(screen.getByRole("button", { name: FIRST.text }))
  expect(open.mock.calls).toEqual([[{ kind: "todos" }], [{ kind: "background" }], [{ kind: "prompt", key: FIRST.key }]])
})

test("automations alone still open the background sheet", async () => {
  await renderSheet(openStore(sessionWith(), [AUTOMATION_FEATURE]))
  expect(screen.getByRole("button", { name: TASKS_LABEL })).toBeOnTheScreen()
})

test("Rename opens the title field, and Save renames the session", async () => {
  const store = openStore(sessionWith(), [])
  const changeSession = jest.fn<AppState["changeSession"]>(async () => {})
  store.setState({ known: { [SESSION]: LISTED }, changeSession })
  await renderSheet(store)
  expect(screen.queryByLabelText(SESSION_TITLE_LABEL)).toBeNull()
  await fireEvent.press(screen.getByRole("button", { name: RENAME_SESSION }))
  expect(screen.getByLabelText(SESSION_TITLE_LABEL)).toHaveDisplayValue(LISTED.title!)
  await fireEvent.changeText(screen.getByLabelText(SESSION_TITLE_LABEL), NEW_TITLE)
  await fireEvent.press(screen.getByRole("button", { name: SAVE_LABEL }))
  expect(changeSession).toHaveBeenCalledWith(LISTED, { title: NEW_TITLE }, SESSION_RENAMED)
})

test("Full screen closes the sheet and puts the chat in full screen", async () => {
  const open = await renderSheet(openStore(sessionWith(), []))
  await fireEvent.press(screen.getByRole("button", { name: FULL_SCREEN }))
  expect(onClose).toHaveBeenCalledTimes(1)
  expect(onFullScreen).toHaveBeenCalledTimes(1)
  expect(open).not.toHaveBeenCalled()
})

test("without a pending revert there is nothing to undo", async () => {
  await renderSheet(openStore(sessionWith(), UNDO_FEATURES))
  expect(screen.queryByRole("button", { name: UNDO_REVERT_LABEL })).toBeNull()
})

test("a pending revert offers its undo", async () => {
  const store = openStore(sessionWith(), UNDO_FEATURES, { pendingRevert: true })
  const unrevert = jest.fn<AppState["unrevert"]>(async () => UNDONE)
  store.setState({ unrevert })
  await renderSheet(store)
  await fireEvent.press(screen.getByRole("button", { name: UNDO_REVERT_LABEL }))
  expect(unrevert).toHaveBeenCalledWith(SESSION)
  expect(screen.getByText(UNDONE)).toBeOnTheScreen()
})
