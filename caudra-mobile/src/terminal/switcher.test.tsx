import { afterEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen } from "@testing-library/react-native"
import { router } from "expo-router"
import { createStore } from "zustand"

import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import type { LinkedNode } from "@/nodes/api"
import { StoreContext, terminalKey, THIS_SERVER, type AppState } from "@/store"
import type { TerminalInfo } from "@/terminal/api"
import { terminalHref, TERMINALS_ROUTE } from "~/navigation/routes"
import { nativeNotifier } from "~/servers/notifier"
import { ALL_TERMINALS, NEW_TERMINAL, SWITCH_TERMINAL, SwitchTerminalButton, TerminalTitle } from "~/terminal/switcher"
import { quietStore } from "~/test/quiet-store"

const NODE = testNodeId("node")
const REMOTE: LinkedNode = { id: NODE, kind: "remote", label: "Laptop", online: true, created_at: null, last_seen: null, revoked_at: null,
  sessions: { total: 0, offline: 0 }, scopes: [], instances: [{ instance: "first", process_kind: "headless", app_version: "1", pid: 1, linked_at: 0,
    policy: { revision: 1, paused: false, allow_new_sessions: false, roots: ["/work"], max_permission_mode: "ask", services: ["terminal"] },
  }],
}
const SHOWN: TerminalInfo = { id: 1, command: null, cwd: "/work/app", exited: false }
const OTHER: TerminalInfo = { id: 2, command: "build", cwd: "/work/tools", exited: true }
const REMOTE_SHELL: TerminalInfo = { id: 1, command: null, cwd: "/work/site", exited: false, node: NODE }
const MOVED_TO = "/work/app/src"
const STARTED = 9
const TITLE = "app"
const COMPUTER = "dev"
const REFUSAL = "No such directory"
const NEW_ROW = "switch-terminal-new"
const ALL_ROW = "switch-terminal-all"
const always = () => () => true
const mockRegistry = createStore(() => ({ servers: [] }))

jest.mock("expo-router", () => ({ router: { replace: jest.fn(), dismissTo: jest.fn() } }))
jest.mock("react-native-safe-area-context", () => require("react-native-safe-area-context/jest/mock").default)
jest.mock("~/servers/provider", () => ({ useServers: () => ({ registry: { state: mockRegistry }, active: null }) }))
afterEach(() => { jest.clearAllMocks(); jest.restoreAllMocks() })

function row(terminal: TerminalInfo) {
  return screen.getByTestId(`switch-terminal-${terminalKey(terminal.id, terminal.node ?? SELF_NODE)}`)
}

async function setup(state: Partial<AppState> = {}) {
  const store = quietStore()
  const open = jest.fn<AppState["openTerminal"]>(async (cwd, _, node) => ({ id: STARTED, command: null, cwd, exited: false, node }))
  const refresh = jest.fn<AppState["refreshTerminals"]>(async () => {})
  store.setState({ connection: "online", nodeListing: { kind: "listed", nodes: [REMOTE] }, terminals: [SHOWN, OTHER, REMOTE_SHELL],
    openTerminal: open, refreshTerminals: refresh, ...state })
  await render(<StoreContext value={store}><TerminalTitle title={TITLE} tint="black" node={SELF_NODE} id={SHOWN.id} current={always} /></StoreContext>)
  await fireEvent.press(screen.getByRole("button", { name: `${SWITCH_TERMINAL}: ${TITLE}` }))
  return { open, refresh }
}

test("the title lists every machine's terminals with the shown one marked, and a choice replaces the screen", async () => {
  const { refresh } = await setup()
  expect(refresh.mock.calls).toEqual([[]])
  expect(row(SHOWN)).toHaveTextContent(`${THIS_SERVER} · Login shell · ${SHOWN.cwd}`, { exact: false })
  expect(row(OTHER)).toHaveTextContent("Exited", { exact: false })
  expect(row(REMOTE_SHELL)).toHaveTextContent(`${REMOTE.label} · Login shell · ${REMOTE_SHELL.cwd}`, { exact: false })
  expect(screen.getAllByRole("button", { selected: true })).toEqual([row(SHOWN)])

  await fireEvent.press(row(SHOWN))
  expect(router.replace).not.toHaveBeenCalled()

  await fireEvent.press(screen.getByRole("button", { name: `${SWITCH_TERMINAL}: ${TITLE}` }))
  await fireEvent.press(row(REMOTE_SHELL))
  expect(jest.mocked(router.replace).mock.calls).toEqual([[terminalHref(NODE, REMOTE_SHELL.id)]])
  expect(screen.queryByTestId("switch-terminal-menu")).toBeNull()
})

test("New terminal starts a shell where the shown one is now, on its machine, and shows it in place", async () => {
  const { open } = await setup({ terminalStatus: { [terminalKey(SHOWN.id, SELF_NODE)]: { title: null, cwd: MOVED_TO, progress: null, attention: false, sync: false } } })
  expect(screen.getByTestId(NEW_ROW)).toHaveTextContent(`${NEW_TERMINAL}${MOVED_TO}`)
  await fireEvent.press(screen.getByTestId(NEW_ROW))
  expect(open).toHaveBeenCalledWith(MOVED_TO, undefined, SELF_NODE, undefined)
  expect(jest.mocked(router.replace).mock.calls).toEqual([[terminalHref(SELF_NODE, STARTED)]])
})

test("New terminal in a computer's terminal starts another shell in that computer", async () => {
  const openComputerTerminal = jest.fn<AppState["openComputerTerminal"]>(async (node, computer) => ({ id: STARTED, command: null, cwd: "/home/ubuntu", exited: false, computer, node }))
  const { open } = await setup({ terminals: [{ ...SHOWN, computer: COMPUTER }], openComputerTerminal })
  expect(screen.getByTestId(NEW_ROW)).toHaveTextContent(`${NEW_TERMINAL}${COMPUTER}`)
  await act(() => fireEvent.press(screen.getByTestId(NEW_ROW)))
  expect(openComputerTerminal.mock.calls).toEqual([[SELF_NODE, COMPUTER, undefined]])
  expect(open).not.toHaveBeenCalled()
  expect(jest.mocked(router.replace).mock.calls).toEqual([[terminalHref(SELF_NODE, STARTED)]])
})

test("a terminal the server refused says why and leaves the screen as it is", async () => {
  const error = jest.spyOn(nativeNotifier, "error").mockImplementation(() => undefined)
  await setup({ openTerminal: async () => REFUSAL })
  await act(() => fireEvent.press(screen.getByTestId(NEW_ROW)))
  expect(error).toHaveBeenCalledWith(REFUSAL)
  expect(router.replace).not.toHaveBeenCalled()
})

test("unreachable, New terminal is off and All terminals still leaves for the list", async () => {
  await setup({ connection: "unreachable" })
  expect(screen.getByTestId(NEW_ROW)).toBeDisabled()
  expect(screen.getByTestId(ALL_ROW)).toHaveTextContent(ALL_TERMINALS)
  await fireEvent.press(screen.getByTestId(ALL_ROW))
  expect(router.dismissTo).toHaveBeenCalledWith(TERMINALS_ROUTE)
})

test("full screen's button opens the same menu", async () => {
  const store = quietStore()
  store.setState({ terminals: [SHOWN], refreshTerminals: async () => {} })
  await render(<StoreContext value={store}><SwitchTerminalButton node={SELF_NODE} id={SHOWN.id} current={always} /></StoreContext>)
  await fireEvent.press(screen.getByRole("button", { name: SWITCH_TERMINAL }))
  expect(screen.getAllByRole("button", { selected: true })).toEqual([row(SHOWN)])
})
