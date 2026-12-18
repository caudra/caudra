import { expect, test } from "bun:test"

import { TEST_PAGE } from "@/test/page"
import { activeTab, ALL_SCOPE, HOME_TAB, CENTER_LAYOUT_KEY, CENTER_LAYOUTS_KEY, DEFAULT_LAYOUT, openTab, parseLayouts, tabId } from "@/center/model"
import { emptySession } from "@/chat/reducer"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import type { LinkedNode } from "@/nodes/api"
import {
  createAppStore,
  FONT_SIZE_KEY,
  newTerminalRefusal,
  NO_TERMINALS_REFUSAL,
  NOT_LINKED_REFUSAL,
  MODE_KEY,
  NO_PLACE_REFUSAL,
  NO_STATUS,
  PREDICT_KEY,
  shownTerminals,
  terminalKey,
  terminalTab,
  type AppStore,
  type TokenStorage,
} from "@/store"
import { terminalPath, terminalsPath, type TerminalInfo, type TerminalSize } from "@/terminal/api"
import { newTerminalDirectory, newTerminalNode } from "#web/lib/session-directory"
import { DEFAULT_MODE } from "@/terminal/adapt"
import { refusedText, type OpenNotice } from "@/terminal/open"
import { DEFAULT_PREDICT } from "@/terminal/predict"
import { DEFAULT_FONT_SIZE, MAX_FONT_SIZE } from "@/terminal/font-size"

const TERMINALS_PATH = terminalsPath()

const DIR = "/work/app"
const PICKED = "/work/picked"
const PICKED_SESSIONS = "/api/n/self/projects/picked/sessions"
const APP_SESSIONS = "/api/n/self/worktrees/app/sessions"
const TERMINAL_PREFIX = "terminal:"
const SHOWN = 2
const GONE = 9
const SESSION = "s1"
const SIZE: TerminalSize = { cols: 120, rows: 40, cellWidth: 9, cellHeight: 17.5, pixelWidth: 1080, pixelHeight: 700 }
const NOT_FOUND = 404
const NO_CONTENT = 204
const BAD_REQUEST = 400
const REFUSAL = "No such directory"
const OPEN_SUFFIX = "/open"
const CLICKED = { path: "src/a.ts", line: 3 }
const CLICKED_TARGET = { worktree: "w1", root: DIR, branch: null, loose: false, path: CLICKED.path, line: CLICKED.line, column: null }

const terminal = (id: number, exited = false): TerminalInfo => ({ id, cwd: DIR, command: null, exited })
const NODE = testNodeId("node")
const REMOTE_ROOT = "/srv/build"
const SEEN = Date.UTC(2026, 9, 30, 12)
const MACHINE: LinkedNode = {
  id: NODE,
  label: "build box",
  kind: "remote",
  online: true,
  instances: [{ instance: "i-node", process_kind: "headless", pid: 1, app_version: "0.2.0", linked_at: SEEN, policy: {
    revision: 1,
    paused: false,
    allow_new_sessions: true,
    max_permission_mode: "auto",
    services: ["terminal"],
    roots: [],
  } }],
  sessions: { total: 0, offline: 0 },
  scopes: [],
  created_at: SEEN,
  last_seen: SEEN,
  revoked_at: null,
}

function memoryStorage(): TokenStorage {
  const items = new Map<string, string>()
  return {
    getItem: (key) => items.get(key) ?? null,
    setItem: (key, value) => void items.set(key, value),
    removeItem: (key) => void items.delete(key),
  }
}

const tabOf = (id: number, node: NodeId = SELF_NODE) => tabId(terminalTab(id, node))

/** A store over a server that runs `running`, recording every request. A
 * new terminal is `started`, or a refusal with that text. */
function rig(running: TerminalInfo[], storage = memoryStorage(), opened: OpenNotice | null = null, started: TerminalInfo | string = terminal(SHOWN)) {
  const requests: { method: string; path: string; body: unknown }[] = []
  const store: AppStore = createAppStore({
    page: TEST_PAGE,
    fetch: (async (path: string, init?: RequestInit) => {
      const method = init?.method ?? "GET"
      requests.push({ method, path, body: init?.body === undefined ? null : JSON.parse(String(init.body)) })
      if (path === TERMINALS_PATH && method === "POST") {
        return typeof started === "string" ? new Response(started, { status: BAD_REQUEST }) : Response.json(started)
      }
      if (path === TERMINALS_PATH) {
        return Response.json(running)
      }
      if (opened !== null && path.endsWith(OPEN_SUFFIX)) {
        return Response.json(opened)
      }
      const known = running.some((info) => path.startsWith(terminalPath(info.id)))
      return new Response(null, { status: known ? NO_CONTENT : NOT_FOUND })
    }) as typeof globalThis.fetch,
    storage,
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  return { store, requests, storage, hear: () => store.getState().hearTerminals(SELF_NODE, running) }
}

test("a reload keeps the terminal tab it showed, while the server still runs it", async () => {
  const storage = memoryStorage()
  storage.setItem(CENTER_LAYOUT_KEY, JSON.stringify(openTab(DEFAULT_LAYOUT, terminalTab(SHOWN, SELF_NODE), { focus: true })))
  const { store, hear } = rig([terminal(1), terminal(SHOWN)], storage)

  hear()

  expect(activeTab(store.getState().center)).toBe(tabOf(SHOWN))
  expect(store.getState().center.groups.main!.tabs).toEqual([HOME_TAB, tabOf(SHOWN), tabOf(1)])
})

test("a reload shows the chat when the terminal it showed is gone", async () => {
  const storage = memoryStorage()
  storage.setItem(CENTER_LAYOUT_KEY, JSON.stringify(openTab(DEFAULT_LAYOUT, terminalTab(GONE, SELF_NODE), { focus: true })))
  const { store, hear } = rig([terminal(1)], storage)

  hear()

  expect(activeTab(store.getState().center)).toBe(HOME_TAB)
  expect(store.getState().center.tabs[tabOf(GONE)]).toBeUndefined()
})

test("refreshing the server's own terminals leaves a linked machine's terminals in place", async () => {
  const { store, requests } = rig([terminal(SHOWN)])
  store.getState().hearTerminals(NODE, [terminal(SHOWN)])
  await store.getState().refreshTerminals(SELF_NODE)
  expect(requests.at(-1)).toEqual({ method: "GET", path: TERMINALS_PATH, body: null })
  expect(store.getState().terminals).toEqual([terminal(SHOWN), { ...terminal(SHOWN), node: NODE }])
})

test("closing the shown terminal deletes it and shows the chat", async () => {
  const { store, requests, storage, hear } = rig([terminal(SHOWN)])
  hear()
  store.getState().focusCenterTab(tabOf(SHOWN))

  await store.getState().closeTerminal(SHOWN)

  expect(requests.at(-1)).toEqual({ method: "DELETE", path: terminalPath(SHOWN), body: null })
  expect(store.getState().terminals).toEqual([])
  expect(activeTab(store.getState().center)).toBe(HOME_TAB)
  expect(parseLayouts(storage.getItem(CENTER_LAYOUTS_KEY))[ALL_SCOPE]!.layout).toEqual(store.getState().center)
})

test("a running terminal gets a tab only where the scope holds its directory and no other scope shows it, and a gone one leaves every scope", () => {
  const { store } = rig([terminal(1)])
  const elsewhere = { root: PICKED, sessions: PICKED_SESSIONS }
  const app = { root: DIR, sessions: APP_SESSIONS }
  const tabs = () => Object.keys(store.getState().center.tabs).filter((id) => id.startsWith(TERMINAL_PREFIX))
  store.getState().hearTerminals(SELF_NODE, [terminal(1)])
  const everyProject = tabs()

  store.getState().pickProject(elsewhere)
  store.getState().hearTerminals(SELF_NODE, [terminal(1), terminal(SHOWN)])
  const outside = tabs()
  store.getState().pickProject(app)
  store.getState().hearTerminals(SELF_NODE, [terminal(1), terminal(SHOWN)])
  const inside = tabs()
  store.getState().hearTerminals(SELF_NODE, [])
  store.getState().pickProject(null)

  expect([everyProject, outside, inside, tabs()]).toEqual([[tabOf(1)], [], [tabOf(SHOWN)], []])
})

test("a terminal a node that did not answer listed keeps its tab", async () => {
  const storage = memoryStorage()
  storage.setItem(CENTER_LAYOUT_KEY, JSON.stringify(openTab(DEFAULT_LAYOUT, terminalTab(1, NODE))))
  const { store, hear } = rig([], storage)

  hear()

  expect(store.getState().center.tabs[tabOf(1, NODE)]).toEqual(terminalTab(1, NODE))
})

test("a file clicked in a terminal's output opens beside it, found from where the terminal said it is", async () => {
  const { store, requests, hear } = rig([terminal(SHOWN)], memoryStorage(), { open: CLICKED_TARGET })
  hear()
  store.getState().updateTerminalStatus(SHOWN, SELF_NODE, { cwd: DIR })

  const refusal = await store.getState().openClickedFile(SHOWN, SELF_NODE, CLICKED)

  expect(refusal).toBeNull()
  expect(requests.at(-1)).toEqual({ method: "POST", path: `${terminalPath(SHOWN)}${OPEN_SUFFIX}`, body: { ...CLICKED, cwd: DIR } })
  expect(activeTab(store.getState().center)).toBe(tabId({ kind: "file", node: SELF_NODE, worktree: CLICKED_TARGET.worktree, path: CLICKED.path }))
})

test("a file clicked in a terminal's output that does not open says why", async () => {
  const refused = { path: CLICKED.path, reason: "No such file" }
  const { store, hear } = rig([terminal(SHOWN)], memoryStorage(), { openRefused: refused })
  hear()

  const refusal = await store.getState().openClickedFile(SHOWN, SELF_NODE, CLICKED)

  expect(refusal).toBe(refusedText(refused))
  expect(Object.values(store.getState().center.tabs).some((tab) => tab.kind === "file")).toBe(false)
})

test("a login shell that exits closes once, taking its tab, while a command that exited stays to be read", async () => {
  const command: TerminalInfo = { ...terminal(SHOWN), command: "make" }
  const { store, requests } = rig([terminal(1), command])
  store.getState().hearTerminals(SELF_NODE, [terminal(1), command])
  const exited = [terminal(1, true), { ...command, exited: true }]

  store.getState().hearTerminals(SELF_NODE, exited)
  store.getState().hearTerminals(SELF_NODE, exited)
  await new Promise((resolve) => setTimeout(resolve, 0))

  expect(requests.filter(({ method }) => method === "DELETE")).toEqual([{ method: "DELETE", path: terminalPath(1), body: null }])
  expect(store.getState().terminals).toEqual([{ ...command, exited: true }])
  expect(store.getState().center.groups.main!.tabs).toEqual([HOME_TAB, tabOf(SHOWN)])
})

test("a login shell the server no longer runs as it resizes closes its tab", async () => {
  const { store } = rig([])
  store.getState().hearTerminals(SELF_NODE, [terminal(GONE)])

  store.getState().resizeTerminal(GONE, SIZE)
  await new Promise((resolve) => setTimeout(resolve, 0))

  expect(store.getState().terminals).toEqual([])
  expect(store.getState().center.tabs[tabOf(GONE)]).toBeUndefined()
  expect(store.getState().terminalError).toBeNull()
})

test("closing a terminal the server already let go of still drops its tab", async () => {
  const { store } = rig([])
  store.setState({ terminals: [terminal(GONE)] })

  await store.getState().closeTerminal(GONE)

  expect(store.getState().terminals).toEqual([])
  expect(store.getState().terminalError).toBeNull()
})

test("what a terminal says of itself lasts until it closes", async () => {
  const { store, hear } = rig([terminal(SHOWN)])
  hear()
  const progress = { state: 1, percent: 40 } as const

  store.getState().updateTerminalStatus(SHOWN, SELF_NODE, { title: "vim", progress })
  store.getState().updateTerminalStatus(SHOWN, SELF_NODE, { attention: true })
  const said = store.getState().terminalStatus[terminalKey(SHOWN, SELF_NODE)]
  await store.getState().closeTerminal(SHOWN)

  expect(said).toEqual({ ...NO_STATUS, title: "vim", progress, attention: true })
  expect(store.getState().terminalStatus).toEqual({})
})

test("a new terminal asks the server for a shell in the directory, and answers the one it started", async () => {
  const { store, requests } = rig([])

  const started = await store.getState().openTerminal(DIR)

  expect(requests).toEqual([{ method: "POST", path: TERMINALS_PATH, body: { cwd: DIR } }])
  expect(started).toEqual(terminal(SHOWN))
})

test("a new terminal the event stream told of before the server answered lists once", async () => {
  const { store, hear } = rig([terminal(SHOWN)])
  const started = store.getState().openTerminal(DIR)
  hear()
  await started

  expect(store.getState().terminals).toEqual([terminal(SHOWN)])
})

test("a terminal the server refused answers why, and keeps it as the terminal error", async () => {
  const { store } = rig([], memoryStorage(), null, REFUSAL)

  const started = await store.getState().openTerminal(DIR)

  expect(started).toBe(REFUSAL)
  expect(store.getState().terminalError).toBe(REFUSAL)
})

test("a resize tells the server the new size", async () => {
  const { store, requests } = rig([terminal(SHOWN)])

  store.getState().resizeTerminal(SHOWN, SIZE)
  await new Promise((resolve) => setTimeout(resolve, 0))

  expect(requests).toEqual([{ method: "PUT", path: terminalPath(SHOWN), body: SIZE }])
})

test("a new terminal starts in the picked project or worktree, else where the open session runs", () => {
  const { store } = rig([])
  const directory = () => newTerminalDirectory(store.getState())
  const nowhere = directory()
  store.setState({ activeSessionId: SESSION, sessions: { [SESSION]: emptySession(SESSION, DIR) } })
  const session = directory()
  store.setState({ group: { root: PICKED, sessions: PICKED_SESSIONS } })

  expect([nowhere, session, directory()]).toEqual([null, DIR, PICKED])
})

/** A store over a server the event stream told runs terminal 1, linked to
 * `machine`, which runs its own terminal 1 at `REMOTE_ROOT`. */
async function twoMachines(machine: LinkedNode = MACHINE) {
  const requests: { method: string; path: string }[] = []
  const store = createAppStore({
    page: TEST_PAGE,
    fetch: (async (path: string, init?: RequestInit) => {
      requests.push({ method: init?.method ?? "GET", path })
      if (path === terminalsPath(NODE)) return Response.json([{ ...terminal(1), cwd: REMOTE_ROOT }])
      return new Response(null, { status: NO_CONTENT })
    }) as typeof globalThis.fetch,
    storage: memoryStorage(),
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  store.setState({ nodeListing: { kind: "listed", nodes: [machine] } })
  store.getState().hearTerminals(SELF_NODE, [terminal(1)])
  await store.getState().refreshTerminals()
  return { store, requests }
}

test("a linked machine's terminals list beside the server's own, and one closes only on its machine", async () => {
  const { store, requests } = await twoMachines()

  expect(store.getState().terminals).toEqual([terminal(1), { ...terminal(1), cwd: REMOTE_ROOT, node: NODE }])
  store.getState().focusCenterTab(tabOf(1, NODE))
  expect(activeTab(store.getState().center)).toBe(tabOf(1, NODE))
  await store.getState().closeTerminal(1, NODE)

  expect(requests.at(-1)).toEqual({ method: "DELETE", path: terminalPath(1, NODE) })
  expect(store.getState().terminals).toEqual([terminal(1)])
  expect(Object.keys(store.getState().center.tabs)).toEqual([HOME_TAB, tabOf(1)])
})

test("a linked machine's terminals the stream tells keep their machine, beside the server's own", () => {
  const { store } = rig([terminal(1)])
  store.setState({ nodeListing: { kind: "listed", nodes: [MACHINE] } })

  store.getState().hearTerminals(SELF_NODE, [terminal(1)])
  store.getState().hearTerminals(NODE, [terminal(1)])

  expect(store.getState().terminals).toEqual([terminal(1), { ...terminal(1), node: NODE }])
  expect(store.getState().center.groups.main!.tabs).toEqual([HOME_TAB, tabOf(1, NODE), tabOf(1)])
})

test("a machine that runs no terminals for this server is not asked for any", async () => {
  const { store, requests } = await twoMachines({ ...MACHINE, instances: MACHINE.instances.map((row) => ({ ...row, policy: { ...row.policy!, services: [] } })) })

  expect(requests).toEqual([])
  expect(newTerminalRefusal(store.getState(), NODE)).toBe(NO_TERMINALS_REFUSAL)
})

test("a revoked machine's terminals leave the tabs, and it starts none", async () => {
  const { store } = await twoMachines()

  store.setState({ nodeListing: { kind: "listed", nodes: [{ ...MACHINE, online: false, revoked_at: SEEN }] } })

  expect(shownTerminals(store.getState())).toEqual([terminal(1)])
  expect(newTerminalRefusal(store.getState(), NODE)).toBe(NOT_LINKED_REFUSAL)
})

test("a new terminal starts on the machine of the picked row, else of the open session", () => {
  const { store } = rig([])
  const node = (): NodeId => newTerminalNode(store.getState())
  store.setState({ activeSessionId: SESSION, sessions: { [SESSION]: emptySession(SESSION, REMOTE_ROOT, NODE) } })
  const session = node()
  store.setState({ group: { root: PICKED, sessions: PICKED_SESSIONS } })

  expect([session, node()]).toEqual([NODE, SELF_NODE])
})

test("local echo starts adaptive, and the setting a page picks holds for the next page", () => {
  const storage = memoryStorage()
  storage.setItem(PREDICT_KEY, "sometimes")
  const { store } = rig([], storage)
  const before = store.getState().terminalPredict

  store.getState().setTerminalPredict("never")

  expect(before).toBe(DEFAULT_PREDICT)
  expect(rig([], storage).store.getState().terminalPredict).toBe("never")
})

test("screen updates start on slow connections, and the setting a page picks holds for the next page", () => {
  const storage = memoryStorage()
  storage.setItem(MODE_KEY, "sometimes")
  const { store } = rig([], storage)
  const before = store.getState().terminalMode

  store.getState().setTerminalMode("sync")

  expect(before).toBe(DEFAULT_MODE)
  expect(rig([], storage).store.getState().terminalMode).toBe("sync")
})

test("terminals start at the default text size, and the size a pinch picks holds for the next page", () => {
  const storage = memoryStorage()
  storage.setItem(FONT_SIZE_KEY, String(MAX_FONT_SIZE + 1))
  const { store } = rig([], storage)
  const before = store.getState().terminalFontSize

  store.getState().setTerminalFontSize(MAX_FONT_SIZE)

  expect(before).toBe(DEFAULT_FONT_SIZE)
  expect(rig([], storage).store.getState().terminalFontSize).toBe(MAX_FONT_SIZE)
})

test("a terminal's status says while its link shows the latest screen", () => {
  const { store } = rig([])
  const sync = () => store.getState().terminalStatus[terminalKey(SHOWN, SELF_NODE)]?.sync
  store.getState().setTerminalMode("sync")

  const link = store.getState().linkTerminal(SHOWN, { write: () => undefined })
  const linked = sync()
  link.setMode("raw")
  link.dispose()

  expect([linked, sync()]).toEqual([true, false])
})

test("a new terminal beside one opens in the same computer, or where the host terminal said it is, or says why not", async () => {
  const guest: TerminalInfo = { ...terminal(GONE), computer: "dev" }
  const { store, requests } = rig([terminal(1), guest])
  const openComputerTerminal = async (_node: NodeId, name: string) => ({ error: name, reason: null })
  store.setState({ openComputerTerminal, terminals: [terminal(1), guest] })
  store.getState().updateTerminalStatus(1, SELF_NODE, { cwd: PICKED })

  expect(await store.getState().openTerminalBeside(GONE, SELF_NODE)).toBe("dev")
  expect(await store.getState().openTerminalBeside(1, SELF_NODE)).toEqual(terminal(SHOWN))
  expect(requests.filter(({ method }) => method === "POST").map(({ body }) => body)).toEqual([expect.objectContaining({ cwd: PICKED })])
  expect(await store.getState().openTerminalBeside(SHOWN + 100, SELF_NODE)).toBe(NO_PLACE_REFUSAL)
})
