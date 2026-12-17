import { afterEach, beforeEach, expect, jest, test } from "@jest/globals"
import { act, fireEvent, render, screen, within } from "@testing-library/react-native"
import { RefreshControl } from "react-native"
import { router } from "expo-router"
import { createStore } from "zustand"

import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import type { LinkedNode } from "@/nodes/api"
import type { ListedSession } from "@/sessions/api"
import { NO_STATUS, StoreContext, terminalKey, type AppState } from "@/store"
import { NO_TERMINALS_REFUSAL } from "@/store/terminals"
import type { TerminalInfo } from "@/terminal/api"
import Home from "~/app/index"
import type { ServerConnection } from "~/servers/connection"
import { terminalHref, TERMINALS_ROUTE } from "~/navigation/routes"
import { OFFLINE } from "~/terminal/new-terminal"
import { RUNNING_TERMINALS } from "~/terminal/running"
import { ALL_TERMINALS, NEW_TERMINAL } from "~/terminal/switcher"
import { quietStore } from "~/test/quiet-store"

const ROOT = "/work"
const NODE = testNodeId("node")
const REMOTE: LinkedNode = { id: NODE, kind: "remote", label: "Laptop", online: true, created_at: null, last_seen: null, revoked_at: null,
  sessions: { total: 0, offline: 0 }, scopes: [], instances: [{ instance: "first", process_kind: "headless", app_version: "1", pid: 1, linked_at: 0,
    policy: { revision: 1, paused: false, allow_new_sessions: false, roots: [ROOT], max_permission_mode: "ask", services: ["terminal"] },
  }],
}
const OWN: TerminalInfo = { id: 1, command: null, cwd: `${ROOT}/app`, exited: false }
const EXITED: TerminalInfo = { id: 2, command: "build", cwd: `${ROOT}/tools`, exited: true }
const REMOTE_SHELL: TerminalInfo = { id: 1, command: null, cwd: `${ROOT}/site`, exited: false, node: NODE }
const SESSION: ListedSession = { id: "live", cwd: ROOT, title: "Ship the release", name: "live" }
const OSC_TITLE = "vim notes.md"
const STARTED = 7
const REFUSAL = "No such directory"
const SERVER_ID = "srv"
const HUB = "Studio"
const mockRegistry = createStore(() => ({ servers: [{ id: SERVER_ID, name: "127.0.0.1", hostName: HUB, addresses: [], lastWorking: null }] }))

jest.mock("expo-router", () => ({
  Stack: { Screen: ({ options }: { options: { headerRight?: (props: { tintColor?: string }) => unknown } }) => options.headerRight?.({}) ?? null },
  Redirect: () => null,
  router: { push: jest.fn() },
  useFocusEffect: (effect: () => void) => require("react").useEffect(effect, [effect]),
}))
jest.mock("react-native-safe-area-context", () => require("react-native-safe-area-context/jest/mock").default)
const mockGrouped = jest.fn<ServerConnection["groupedSessions"]>(async () => ({ sessions: [SESSION], nextCursor: null }))
jest.mock("~/servers/provider", () => ({ useServers: () => ({ registry: { state: mockRegistry }, active: { id: SERVER_ID, reconnect: async () => undefined, groupedSessions: mockGrouped } }) }))
jest.mock("~/navigation/remember-screen", () => ({ useLastScreen: () => undefined }))
jest.mock("~/servers/connection-note", () => ({ ConnectionNote: () => null }))
// Home mounts the same VirtualizedList as the session-list suite.
beforeEach(() => { jest.useFakeTimers() })
afterEach(async () => {
  await act(() => jest.runOnlyPendingTimers())
  jest.useRealTimers()
  jest.clearAllMocks()
})

async function setup(state: Partial<AppState> = {}) {
  const store = quietStore()
  const open = jest.fn<AppState["openTerminal"]>(async (cwd, _, node) => ({ id: STARTED, command: null, cwd, exited: false, node }))
  const refresh = jest.fn<AppState["refreshTerminals"]>(async () => {})
  store.setState({ connection: "online", listed: [], nodeListing: { kind: "listed", nodes: [REMOTE] },
    projectTree: [{ id: "app", name: "App", root: ROOT, sessions: [], worktrees: [] }],
    refreshNodes: async () => {}, refreshProjects: async () => {}, refreshSessions: async () => {}, refreshLooked: async () => {}, refreshNotifications: async () => {},
    openTerminal: open, refreshTerminals: refresh, ...state })
  await render(<StoreContext value={store}><Home /></StoreContext>)
  return { open, refresh }
}

async function pickTerminal() {
  await fireEvent.press(screen.getByRole("button", { name: NEW_TERMINAL }))
  return within(screen.getByTestId("new-terminal-sheet"))
}

test("the header's terminal button starts a shell in the chosen directory and opens it", async () => {
  const { open } = await setup()
  const sheet = await pickTerminal()
  await fireEvent.press(sheet.getByRole("button", { name: ROOT }))
  expect(open).toHaveBeenCalledWith(ROOT, undefined, SELF_NODE)
  expect(jest.mocked(router.push).mock.calls).toEqual([[terminalHref(SELF_NODE, STARTED)]])
  expect(screen.queryByTestId("new-terminal-sheet")).toBeNull()
})

test("the picker starts the shell on the machine chosen, in a directory it serves", async () => {
  const cwd = `${ROOT}/site`
  const { open } = await setup({ nodeProjects: { [NODE]: [{ id: "site", name: "Site", root: cwd, sessions: [], worktrees: [] }] } })
  const sheet = await pickTerminal()
  expect(sheet.queryByRole("button", { name: cwd })).toBeNull()
  await fireEvent.press(sheet.getByRole("radio", { name: REMOTE.label }))
  await fireEvent.press(sheet.getByRole("button", { name: cwd }))
  expect(open).toHaveBeenCalledWith(cwd, undefined, NODE)
  expect(jest.mocked(router.push).mock.calls).toEqual([[terminalHref(NODE, STARTED)]])
})

test("a shell the server refused says why in the picker and opens nothing", async () => {
  await setup({ openTerminal: async () => REFUSAL })
  const sheet = await pickTerminal()
  await act(() => fireEvent.press(sheet.getByRole("button", { name: ROOT })))
  expect(sheet.getByTestId("new-terminal-error")).toHaveTextContent(REFUSAL)
  expect(router.push).not.toHaveBeenCalled()
})

test("a machine with no terminal service shows its refusal instead of directories", async () => {
  await setup({ nodeListing: { kind: "listed", nodes: [{ ...REMOTE, instances: [] }] } })
  const sheet = await pickTerminal()
  await fireEvent.press(sheet.getByRole("radio", { name: REMOTE.label }))
  expect(sheet.getByText(NO_TERMINALS_REFUSAL)).toBeTruthy()
  expect(sheet.queryByTestId("shell-directory")).toBeNull()
})

test("Workspace opens a specific checkout and keeps its machine when starting a session", async () => {
  const tree = { id: "feature", branch: "feature", main: false, root: "/feature", sessions: [{ id: SESSION.id, cwd: "/feature", title: "A feature", updated_at: 1 }] }
  await setup({ projectTree: [{ id: "app", name: "App", root: ROOT, worktrees: [tree], sessions: [] }] })
  await fireEvent.press(screen.getByTestId("nav-workspace"))
  await fireEvent.press(screen.getByText("Projects"))
  await fireEvent.press(screen.getByText(tree.branch))
  expect(screen.getByTestId(`session-${SESSION.id}`)).toBeTruthy()
  expect(screen.queryByText(tree.sessions[0].title)).toBeNull()
  expect(mockGrouped).toHaveBeenCalledWith(expect.objectContaining({ root: tree.root, node: SELF_NODE }), undefined)
  await fireEvent.press(screen.getByLabelText("New session here"))
  expect(router.push).toHaveBeenCalledWith({ pathname: "/new", params: { node: SELF_NODE, projectId: "app", checkout: tree.id } })
  await fireEvent.press(screen.getByTestId("nav-home"))
  expect(screen.getByTestId("nav-home")).toBeSelected()
  await fireEvent.press(screen.getByTestId("nav-workspace"))
  expect(screen.getByTestId(`session-${SESSION.id}`)).toBeTruthy()
})

test("offline, the picker says so and offers no directory", async () => {
  await setup({ connection: "unreachable" })
  const sheet = await pickTerminal()
  expect(sheet.getByText(OFFLINE)).toBeTruthy()
  expect(sheet.queryByTestId("shell-directory")).toBeNull()
})

test("home lists every machine's running terminals with their titles, and a tap opens one", async () => {
  await setup({ listed: [SESSION], terminals: [OWN, EXITED, REMOTE_SHELL], terminalStatus: { [terminalKey(OWN.id, SELF_NODE)]: { ...NO_STATUS, title: OSC_TITLE } } })
  const section = within(screen.getByTestId("home-terminals"))
  expect(screen.getAllByRole("header").map((header) => header.props.children)).toEqual([RUNNING_TERMINALS, "Resume"])
  expect(screen.getByTestId(`home-terminal-${terminalKey(OWN.id, SELF_NODE)}`)).toHaveTextContent(`${OSC_TITLE}Running${HUB} · Login shell · ${OWN.cwd}`)
  expect(screen.getByTestId(`home-terminal-${terminalKey(REMOTE_SHELL.id, NODE)}`)).toHaveTextContent(`${REMOTE.label} · Login shell · ${REMOTE_SHELL.cwd}`, { exact: false })
  expect(screen.queryByTestId(`home-terminal-${terminalKey(EXITED.id, SELF_NODE)}`)).toBeNull()

  await fireEvent.press(screen.getByTestId(`home-terminal-${terminalKey(REMOTE_SHELL.id, NODE)}`))
  expect(router.push).toHaveBeenCalledWith(terminalHref(NODE, REMOTE_SHELL.id))
  await fireEvent.press(section.getByRole("link", { name: ALL_TERMINALS }))
  expect(router.push).toHaveBeenLastCalledWith(TERMINALS_ROUTE)
})

test("home shows no terminal section when nothing runs", async () => {
  await setup({ terminals: [EXITED] })
  expect(screen.queryByTestId("home-terminals")).toBeNull()
  expect(screen.queryByText(RUNNING_TERMINALS)).toBeNull()
})

test("home lists the linked machines' terminals when it shows and on pull", async () => {
  const { refresh } = await setup()
  expect(refresh.mock.calls).toEqual([[]])
  const { latestRef } = RefreshControl as typeof RefreshControl & { latestRef: RefreshControl }
  await act(async () => { await latestRef.props.onRefresh!() })
  expect(refresh.mock.calls).toEqual([[], []])
})

test("home asks no machine for terminals when none runs them", async () => {
  const { refresh } = await setup({ nodeListing: { kind: "listed", nodes: [{ ...REMOTE, instances: [] }] } })
  const { latestRef } = RefreshControl as typeof RefreshControl & { latestRef: RefreshControl }
  await act(async () => { await latestRef.props.onRefresh!() })
  expect(refresh).not.toHaveBeenCalled()
})
