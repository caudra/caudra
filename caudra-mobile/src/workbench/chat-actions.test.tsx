import { afterEach, beforeEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen } from "@testing-library/react-native"
import { router } from "expo-router"

import { emptySession } from "@/chat/reducer"
import { SELF_NODE } from "@/lib/node"
import { StoreContext, type AppState } from "@/store"
import type { TerminalInfo } from "@/terminal/api"
import { terminalHref } from "~/navigation/routes"
import { nativeNotifier } from "~/servers/notifier"
import { quietStore } from "~/test/quiet-store"
import { ChatActions } from "~/workbench/chat-actions"

const SESSION = "s1"
const CWD = "/work/app"
const STARTED: TerminalInfo = { id: 7, cwd: CWD, command: null, exited: false }
/** A shell another client started in the same directory at the same time. */
const ELSEWHERE: TerminalInfo = { ...STARTED, id: 8 }
const REFUSAL = "No such directory"
const mockSight = { focused: true }
const close = jest.fn()

jest.mock("expo-router", () => ({ router: { push: jest.fn() }, useIsFocused: () => mockSight.focused }))

beforeEach(() => {
  mockSight.focused = true
})

afterEach(() => {
  jest.restoreAllMocks()
  jest.clearAllMocks()
})

async function setup(openTerminal: AppState["openTerminal"]) {
  const store = quietStore()
  store.setState({ sessions: { [SESSION]: emptySession(SESSION, CWD) }, openTerminal })
  const tree = () => (
    <StoreContext value={store}>
      <ChatActions sessionId={SESSION} onClose={close} />
    </StoreContext>
  )
  const view = await render(tree())
  return { store, rerender: () => act(async () => view.rerender(tree())) }
}

test("the Terminal action opens the shell the server started, not another in the same directory", async () => {
  const { store } = await setup(async () => {
    store.setState({ terminals: [ELSEWHERE, STARTED] })
    return STARTED
  })
  await fireEvent.press(screen.getByTestId("chat-terminal"))
  expect(jest.mocked(router.push).mock.calls).toEqual([[terminalHref(SELF_NODE, STARTED.id)]])
  expect(close).toHaveBeenCalledTimes(1)
})

test("the Terminal action says why the server started no shell", async () => {
  const error = jest.spyOn(nativeNotifier, "error").mockImplementation(() => undefined)
  await setup(async () => REFUSAL)
  await fireEvent.press(screen.getByTestId("chat-terminal"))
  expect(error).toHaveBeenCalledWith(REFUSAL)
  expect(router.push).not.toHaveBeenCalled()
  expect(close).not.toHaveBeenCalled()
})

test("a shell that starts after the chat went away opens nothing", async () => {
  const started = Promise.withResolvers<TerminalInfo>()
  const { rerender } = await setup(() => started.promise)
  await fireEvent.press(screen.getByTestId("chat-terminal"))
  mockSight.focused = false
  await rerender()
  await act(async () => started.resolve(STARTED))
  expect(router.push).not.toHaveBeenCalled()
})
