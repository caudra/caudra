import type { PlanEntry } from "@agentclientprotocol/sdk"
import { afterEach, expect, jest, test } from "@jest/globals"
import { fireEvent, render, screen } from "@testing-library/react-native"

import { FORK_FEATURE, RETRY_FEATURE, REWIND_FEATURE } from "@/acp/composer"
import { AUTOMATION_FEATURE, REVERT_AT_FEATURE, REVERT_FEATURE, UNREVERT_FEATURE } from "@/acp/controls"
import { panelTitle } from "@/chat/todos/model"
import { UNDO_REVERT_LABEL } from "@/controls/model"
import { FULL_SCREEN } from "@/navigation/full-screen"
import { LIST_FEATURE, TASKS_LABEL } from "@/orchestration/model"
import type { ListedSession } from "@/sessions/api"
import { SAVE_LABEL, SESSION_RENAMED, SESSION_TITLE_LABEL } from "@/sessions/rename"
import { StoreContext, type AppState, type AppStore } from "@/store"
import { SessionControlsSheet } from "~/chat/session-controls"
import { openStore, promptItem, SESSION, sessionWith } from "~/test/chat-session"

const FIRST = promptItem("msg_01h455vb4pex5vsknk084sn02q", "Find the failing test")
const LAST = promptItem("msg_01h455vb4pex5vsknk084sn02r", "Fix it")
const TODOS: PlanEntry[] = [{ content: "Read the log", status: "completed", priority: "medium" }, { content: "Patch the parser", status: "in_progress", priority: "medium" }]
const LISTED: ListedSession = { id: SESSION, cwd: "/repo", title: "Flaky test", name: "Flaky test" }
const NEW_TITLE = "Parser fix"
const UNDONE = "Revert undone."
const UNDO_FEATURES = [REVERT_FEATURE, REVERT_AT_FEATURE, UNREVERT_FEATURE]
const SECTIONS = ["open-todos", "open-background", "controls-prompts", "undo-revert"]

jest.mock("react-native-safe-area-context", () => ({ useSafeAreaInsets: () => ({ top: 0, bottom: 0, left: 0, right: 0 }) }))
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

test("Save renames the session", async () => {
  const store = openStore(sessionWith(), [])
  const changeSession = jest.fn<AppState["changeSession"]>(async () => {})
  store.setState({ known: { [SESSION]: LISTED }, changeSession })
  await renderSheet(store)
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
