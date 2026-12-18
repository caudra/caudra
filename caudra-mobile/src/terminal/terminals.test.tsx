import { afterEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen } from "@testing-library/react-native"
import { Alert, RefreshControl } from "react-native"
import { router } from "expo-router"

import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import type { LinkedNode } from "@/nodes/api"
import { NO_STATUS, StoreContext, terminalKey, type AppState } from "@/store"
import { NO_TERMINALS_REFUSAL } from "@/store/terminals"
import type { TerminalInfo } from "@/terminal/api"
import { progressLabel } from "@/terminal/signals"
import TerminalsScreen from "~/app/terminals"
import { terminalHref } from "~/navigation/routes"
import { quietStore } from "~/test/quiet-store"

const ROOT = "/work"
const NODE = testNodeId("node")
const REMOTE: LinkedNode = { id: NODE, kind: "remote", label: "Laptop", online: true, created_at: null, last_seen: null, revoked_at: null,
  sessions: { total: 0, offline: 0 }, scopes: [], instances: [{ instance: "first", process_kind: "headless", app_version: "1", pid: 1, linked_at: 0,
    policy: { revision: 1, paused: false, allow_new_sessions: false, roots: [ROOT], max_permission_mode: "ask", services: ["terminal"] },
  }],
}
const RUNNING: TerminalInfo = { id: 1, command: null, cwd: `${ROOT}/app`, exited: false }
const EXITED: TerminalInfo = { id: 2, command: "build", cwd: `${ROOT}/tools`, exited: true }
const mockActive = {}
const STARTED = 7
/** A shell another client started in the same directory at the same time. */
const ELSEWHERE = 8
const REFUSAL = "No such directory"

jest.mock("expo-router", () => ({ Stack: { Screen: () => null }, router: { push: jest.fn() },
  useFocusEffect: (effect: () => void) => require("react").useEffect(effect, [effect]),
}))
jest.mock("~/servers/provider", () => ({ useServers: () => ({ active: mockActive }) }))
jest.mock("react-native-safe-area-context", () => ({ useSafeAreaInsets: () => ({ top: 0, bottom: 0, left: 0, right: 0 }) }))
jest.mock("~/servers/use-server-name", () => ({ useServerName: () => "Studio" }))
afterEach(() => { jest.restoreAllMocks(); jest.clearAllMocks() })

async function setup(state: Partial<AppState> = {}) {
  const store = quietStore()
  const refresh = jest.fn<AppState["refreshTerminals"]>(async () => {})
  const close = jest.fn<AppState["closeTerminal"]>(async () => null)
  const open = jest.fn<AppState["openTerminal"]>(async (cwd, _, node) => {
    const started = { ...RUNNING, id: STARTED, node, cwd }
    const elsewhere = { ...started, id: ELSEWHERE }
    store.setState(previous => ({ terminals: [...previous.terminals, elsewhere, started] }))
    return started
  })
  store.setState({ connection: "online", nodeListing: { kind: "listed", nodes: [REMOTE] },
    refreshNodes: async () => {}, refreshProjects: async () => {}, refreshTerminals: refresh, closeTerminal: close, openTerminal: open, ...state,
  })
  const view = await render(<StoreContext value={store}><TerminalsScreen /></StoreContext>)
  return { refresh, close, open, view }
}

test("shows status and command on the selected machine and opens an existing terminal without starting one", async () => {
  const { open } = await setup({ terminals: [RUNNING, EXITED, { ...RUNNING, node: NODE, cwd: ROOT }] })
  for (const text of ["app", `Login shell · ${RUNNING.cwd}`, "Running", "build", EXITED.cwd, "Exited"]) expect(screen.getByText(text)).toBeTruthy()
  await fireEvent.press(screen.getByRole("radio", { name: REMOTE.label }))
  expect(screen.queryByText(EXITED.cwd)).toBeNull()
  await fireEvent.press(screen.getByTestId(`terminal-${RUNNING.id}`))
  expect(router.push).toHaveBeenCalledWith(terminalHref(NODE, RUNNING.id))
  expect(open).not.toHaveBeenCalled()
})

test("a running terminal's row shows the progress its program last reported, and an exited one's none", async () => {
  const progress = { state: 1, percent: 30 } as const
  await setup({
    terminals: [RUNNING, EXITED],
    terminalStatus: { [terminalKey(RUNNING.id, SELF_NODE)]: { ...NO_STATUS, progress }, [terminalKey(EXITED.id, SELF_NODE)]: { ...NO_STATUS, progress } },
  })
  expect(screen.getByTestId("terminal-progress-pill")).toHaveTextContent(progressLabel(progress))
})

test("End asks before closing a running terminal but closes an exited one directly", async () => {
  const alert = jest.spyOn(Alert, "alert").mockImplementation(() => {})
  const { close } = await setup({ terminals: [RUNNING, EXITED] })
  await fireEvent.press(screen.getByTestId(`terminal-more-${RUNNING.id}`))
  await fireEvent.press(screen.getByRole("button", { name: "End app" }))
  expect(close).not.toHaveBeenCalled()
  const buttons = alert.mock.calls[0]![2]!
  expect(buttons).toContainEqual({ text: "Cancel", style: "cancel" })
  await act(() => buttons.find(button => button.style === "destructive")!.onPress!())
  expect(close).toHaveBeenCalledWith(RUNNING.id, SELF_NODE)
  await fireEvent.press(screen.getByTestId(`terminal-more-${EXITED.id}`))
  await fireEvent.press(screen.getByRole("button", { name: "End build" }))
  expect(close).toHaveBeenCalledWith(EXITED.id, SELF_NODE)
  expect(alert).toHaveBeenCalledTimes(1)
})

test("New shell starts in the chosen worktree on its machine and opens the new ID", async () => {
  const cwd = `${ROOT}/feature`
  const { open } = await setup({ nodeProjects: { [NODE]: [{ id: "app", name: "App", root: ROOT, sessions: [], worktrees: [
    { id: "branch", root: cwd, branch: "feature", main: false, sessions: [] },
  ] }] }, terminals: [{ ...RUNNING, node: NODE, cwd }] })
  await fireEvent.press(screen.getByRole("radio", { name: REMOTE.label }))
  await fireEvent.press(screen.getByRole("button", { name: "New shell" }))
  await fireEvent.press(screen.getByRole("button", { name: cwd }))
  expect(open).toHaveBeenCalledWith(cwd, undefined, NODE)
  expect(jest.mocked(router.push).mock.calls).toEqual([[terminalHref(NODE, STARTED)]])
})

test("a shell the server refused says why and opens nothing", async () => {
  await setup({ projectTree: [{ id: "app", name: "App", root: ROOT, sessions: [], worktrees: [] }],
    openTerminal: async () => REFUSAL })
  await fireEvent.press(screen.getByRole("button", { name: "New shell" }))
  await fireEvent.press(screen.getByRole("button", { name: ROOT }))
  expect(screen.getByTestId("terminals-error")).toHaveTextContent(REFUSAL)
  expect(router.push).not.toHaveBeenCalled()
})

test("a shell that starts after the screen went away opens nothing", async () => {
  const started = Promise.withResolvers<TerminalInfo>()
  const { view } = await setup({ projectTree: [{ id: "app", name: "App", root: ROOT, sessions: [], worktrees: [] }],
    openTerminal: () => started.promise })
  await fireEvent.press(screen.getByRole("button", { name: "New shell" }))
  await fireEvent.press(screen.getByRole("button", { name: ROOT }))
  await view.unmount()
  await act(async () => started.resolve({ ...RUNNING, id: STARTED, cwd: ROOT }))
  expect(router.push).not.toHaveBeenCalled()
})

test("a machine with no terminal service shows its refusal instead of starting a shell", async () => {
  await setup({ nodeListing: { kind: "listed", nodes: [{ ...REMOTE, instances: [] }] } })
  await fireEvent.press(screen.getByRole("radio", { name: REMOTE.label }))
  expect(screen.getByText(NO_TERMINALS_REFUSAL)).toBeTruthy()
  expect(screen.getByRole("button", { name: "New shell" })).toBeDisabled()
})

test("an empty machine refreshes on focus and pull", async () => {
  const { refresh } = await setup()
  expect(refresh.mock.calls).toEqual([[SELF_NODE]])
  expect(screen.getByText("No terminals on this machine.")).toBeTruthy()
  const { latestRef } = RefreshControl as typeof RefreshControl & { latestRef: RefreshControl }
  await act(async () => { await latestRef.props.onRefresh!() })
  expect(refresh.mock.calls).toEqual([[SELF_NODE], [SELF_NODE]])
})
