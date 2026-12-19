import { afterEach, expect, mock, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { CenterArea } from "#web/center/center-area"
import { activeTab, HOME_TAB } from "@/center/model"
import { ADDS_PROJECT, COMPUTERS_SECTION, NEW_BROWSER_TAB, NEW_BROWSER_TAB_IN, NEW_FILE, NEW_TERMINAL_IN, OPEN_SECTION, TEXT_DRAFT, useNewTabItems } from "#web/center/new-tab-items"
import type { ChatSession } from "@/chat/types"
import { emptySession } from "@/chat/reducer"
import { computersPath, type Computer } from "@/computers/api"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { EVENTS_PATH } from "@/events/stream"
import { SELF_NODE, type NodeId } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import type { LinkedNode } from "@/nodes/api"
import { projectsPath, type Project } from "@/projects/api"
import { appRouter } from "#web/router"
import { createAppStore, StoreContext, type AppStore } from "@/store"
import { NO_TERMINALS_REFUSAL } from "@/store/terminals"
import { drawnWith } from "#web/test/drawn"
import type { NewFileKind } from "@/workbench/new-file"

const MAIN = "/work/app"
const LINKED = "/work/app.worktrees/login"
const NOTES = "/work/notes"
const REMOTE_ROOT = "/srv/build"
const NODE = testNodeId("node")
const INSTANCE = "i-node"
const SEEN = Date.UTC(2026, 9, 30, 12)
const OPEN_IN = '[data-testid="open-in"]'
const COMPUTERS = computersPath()
const RUNNING_COMPUTER = "dev"
const STOPPED_COMPUTER = "old"

const APP: Project = {
  id: "app",
  root: MAIN,
  name: "app",
  worktrees: [
    { id: "main", root: MAIN, branch: "main", main: true, sessions: [] },
    { id: "login", root: LINKED, branch: "feature/login", main: false, sessions: [] },
  ],
  sessions: [],
}
const NOT_GIT: Project = { id: "notes", root: NOTES, name: "notes", worktrees: null, sessions: [] }
const REMOTE: Project = { id: "build", root: REMOTE_ROOT, name: "build", worktrees: null, sessions: [] }
const LOCAL_NODE = testNodeId("local_node")
const SESSION = "ses_01m7xcgkxdexaadrxdjna40jna"
const NO_TERMINALS_NODE: LinkedNode = {
  id: NODE,
  label: "build box",
  kind: "remote",
  online: true,
  instances: [{ instance: INSTANCE, process_kind: "headless", pid: 1, app_version: "0.2.0", linked_at: SEEN, policy: {
    revision: 1,
    paused: false,
    allow_new_sessions: true,
    max_permission_mode: "auto",
    services: ["workbench"],
    roots: [REMOTE_ROOT],
  } }],
  sessions: { total: 0, offline: 0 },
  scopes: [],
  created_at: SEEN,
  last_seen: SEEN,
  revoked_at: null,
}
const TERMINAL_OF_THIS_MACHINE: LinkedNode = { ...NO_TERMINALS_NODE, id: LOCAL_NODE, label: "terminal", kind: "local" }

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const realFetch = globalThis.fetch
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) act(() => root.unmount())
  document.body.replaceChildren()
  globalThis.fetch = realFetch
})

/** An online page with no session open nor project picked, listing the
 * server's projects and a linked machine's that runs no terminals. */
function nowhere() {
  return menuAt("/")
}

/** The `+` menu of a page at `path`, which lists the nodes `nodes` and holds
 * `sessions`, open. */
async function menuAt(path: string, nodes: LinkedNode[] = [NO_TERMINALS_NODE], sessions: Record<string, ChatSession> = {}, computers: Computer[] | null = null) {
  const remotePath = projectsPath(NODE)
  const computerReads: string[] = []
  globalThis.fetch = (() => new Promise<Response>(() => undefined)) as unknown as typeof globalThis.fetch
  const store: AppStore = createAppStore({
    fetch: (async (path: string) => {
      if (path === EVENTS_PATH) return new Promise<Response>(() => undefined)
      if (path === projectsPath()) return Response.json([APP, NOT_GIT])
      if (path === remotePath) return Response.json([REMOTE])
      if (path.startsWith(COMPUTERS)) {
        computerReads.push(path)
        if (computers === null) return new Response("Not Found", { status: 404 })
        return Response.json(path === COMPUTERS ? computers : { installed: true, install: { state: "idle" } })
      }
      return Response.json([])
    }) as unknown as typeof globalThis.fetch,
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  const openTerminal = mock(async (_cwd: string, _command?: string, _node?: NodeId) => "")
  const openComputerTerminal = mock(async (_node: NodeId, name: string) => ({ error: name, reason: null }))
  store.setState({ connection: "online", openTerminal, openComputerTerminal, nodeListing: { kind: "listed", nodes }, sessions })
  await store.getState().refreshProjects()
  const router = appRouter(createMemoryHistory({ initialEntries: [path] }))
  await router.load()
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () =>
    root.render(
      <RouterContextProvider router={router}>
        <StoreContext.Provider value={store}>
          <TooltipProvider>
            <CenterArea flat={false} />
          </TooltipProvider>
        </StoreContext.Provider>
      </RouterContextProvider>
    )
  )
  const readsBefore = computerReads.length
  await openMenu()
  return { store, openTerminal, openComputerTerminal, computerReads, readsBefore }
}

async function openMenu() {
  const trigger = document.querySelector<HTMLElement>('[aria-label="New tab"]')!
  await act(async () => trigger.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, button: 0 })))
}

async function openSubmenu(testId: string): Promise<HTMLElement[]> {
  await act(async () => document.querySelector<HTMLElement>(`[data-testid="${testId}"]`)!.click())
  return [...document.querySelectorAll<HTMLElement>(OPEN_IN)]
}

test("a listing that moves no more than a session's time leaves the New menu as it was", async () => {
  const store: AppStore = createAppStore({
    fetch: () => new Promise<Response>(() => undefined),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  const listing = (updatedAt: number): Project => ({ ...NOT_GIT, sessions: [{ id: SESSION, title: "Write the notes", cwd: NOTES, updated_at: updatedAt }] })
  store.setState({ connection: "online" })
  store.getState().hearProjects(SELF_NODE, [APP, listing(1)])
  const router = appRouter(createMemoryHistory({ initialEntries: ["/"] }))
  await router.load()
  function Probe() {
    useNewTabItems("main")
    return null
  }
  const container = document.createElement("div")
  const root = createRoot(container)
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}><Probe /></StoreContext.Provider>
    </RouterContextProvider>
  ))
  const before = drawnWith(container, Probe)

  await act(async () => store.getState().hearProjects(SELF_NODE, [APP, listing(2)]))

  expect(drawnWith(container, Probe)).toBe(before)
})

test("with nowhere to open in, the menu offers to pick the place", async () => {
  await nowhere()

  expect(document.querySelector('[data-testid="new-terminal"]')?.textContent).toContain(NEW_TERMINAL_IN)
  expect(document.querySelector('[data-testid="new-browser-tab"]')?.textContent).toContain(NEW_BROWSER_TAB_IN)
})

test("New session leads the menu and opens a new session tab in the pane, shown and focused", async () => {
  const { store } = await nowhere()
  const items = [...document.querySelectorAll('[role="menuitem"]')]
  expect(items[0]?.getAttribute("data-testid")).toBe("new-chat")

  await act(async () => document.querySelector<HTMLElement>('[data-testid="new-chat"]')!.click())

  const center = store.getState().center
  const opened = activeTab(center)!
  expect(center.tabs[opened]).toMatchObject({ kind: "chat-new", node: SELF_NODE })
  expect(opened).not.toBe(HOME_TAB)
  expect(center.chat).toBe(opened)
})

test("the menu groups what it opens and the files it makes, without Home", async () => {
  await nowhere()

  const items = [...document.querySelectorAll('[role="menuitem"]')].map((item) => item.getAttribute("data-testid"))
  expect(items).toEqual(["new-chat", "new-terminal", "new-browser-tab", "new-markdown", "new-sheet", "new-drawing", "new-document", "new-file"])
  const labels = [...document.querySelectorAll('[data-slot="dropdown-menu-label"]')].map((label) => label.textContent)
  expect(labels).toEqual([OPEN_SECTION, NEW_FILE])
})

test("Text draft opens Untitled-1 in the pane, shown", async () => {
  const { store } = await nowhere()
  expect(document.querySelector('[data-testid="new-file"]')?.textContent).toContain(TEXT_DRAFT)

  await act(async () => document.querySelector<HTMLElement>('[data-testid="new-file"]')!.click())

  const center = store.getState().center
  expect(center.tabs[activeTab(center)!]).toMatchObject({ kind: "untitled", number: 1 })
})

test.each<[string, NewFileKind]>([
  ["new-markdown", "markdown"],
  ["new-sheet", "sheet"],
  ["new-drawing", "drawing"],
  ["new-document", "document"],
])("%s asks where the new file goes, for the pane", async (testId, kind) => {
  const { store } = await nowhere()

  await act(async () => document.querySelector<HTMLElement>(`[data-testid="${testId}"]`)!.click())

  expect(store.getState().creatingFile).toEqual({ kind, group: "main" })
})

test("a new terminal opens in the checkout chosen, and a machine that runs none greys out its own", async () => {
  const { openTerminal } = await nowhere()

  const places = await openSubmenu("new-terminal")
  expect(places.map((place) => place.getAttribute("data-disabled") !== null)).toEqual([false, false, false, true])
  expect(places.at(-1)!.textContent).toContain(NO_TERMINALS_REFUSAL)
  await act(async () => places[1]!.click())

  expect(openTerminal.mock.calls).toEqual([[LINKED, undefined, SELF_NODE]])
})

test("a new browser tab opens for the project chosen, on its machine", async () => {
  const { store } = await nowhere()

  const places = await openSubmenu("new-browser-tab")
  expect(places.map((place) => place.firstElementChild?.textContent)).toEqual([APP.name, NOT_GIT.name, REMOTE.name])
  await act(async () => places[2]!.click())

  const tabs = Object.values(store.getState().center.tabs)
  expect(tabs).toContainEqual(expect.objectContaining({ kind: "browser-new", node: NODE, project: REMOTE.id }))
})

test.each<[string, NodeId, string, NodeId, string]>([
  ["a terminal of this machine opens the server's project", LOCAL_NODE, LINKED, SELF_NODE, APP.id],
  ["a linked machine opens its own project", NODE, REMOTE_ROOT, NODE, REMOTE.id],
])("a new browser tab of a session held by %s, without adding it first", async (_, holder, cwd, node, project) => {
  const { store } = await menuAt(`/sessions/${SESSION}`, [NO_TERMINALS_NODE, TERMINAL_OF_THIS_MACHINE], {
    [SESSION]: emptySession(SESSION, cwd, holder),
  })

  const item = document.querySelector<HTMLElement>('[data-testid="new-browser-tab"]')!
  expect(item.textContent).toBe(NEW_BROWSER_TAB)
  expect(document.body.textContent).not.toContain(ADDS_PROJECT)
  await act(async () => item.click())

  const tabs = Object.values(store.getState().center.tabs)
  expect(tabs).toContainEqual(expect.objectContaining({ kind: "browser-new", node, project }))
})

test("a server that runs computers reads them while the menu is open, and opens a terminal in a running one", async () => {
  const { openComputerTerminal, computerReads, readsBefore } = await menuAt("/", [NO_TERMINALS_NODE], {}, [computer(RUNNING_COMPUTER, "running"), computer(STOPPED_COMPUTER, "stopped")])
  await act(async () => undefined)

  expect(readsBefore).toBe(0)
  expect(computerReads).toContain(COMPUTERS)
  const labels = [...document.querySelectorAll('[data-slot="dropdown-menu-label"]')].map((label) => label.textContent)
  expect(labels).toEqual([OPEN_SECTION, COMPUTERS_SECTION, NEW_FILE])
  const places = await openSubmenu("computer-terminal")
  expect(places.map((place) => place.firstElementChild?.textContent)).toEqual([RUNNING_COMPUTER])
  await act(async () => places[0]!.click())

  expect(openComputerTerminal.mock.calls[0]?.slice(0, 2)).toEqual([SELF_NODE, RUNNING_COMPUTER])
})

test("a running computer's desktop opens in a tab, and only a computer with a desktop offers one", async () => {
  const desktop = { ...computer(RUNNING_COMPUTER, "running"), capabilities: { desktop: true, a11y: false, user: "ubuntu" } }
  const { store } = await menuAt("/", [NO_TERMINALS_NODE], {}, [desktop, computer(STOPPED_COMPUTER, "running")])
  await act(async () => undefined)

  const places = await openSubmenu("computer-desktop")
  expect(places.map((place) => place.firstElementChild?.textContent)).toEqual([RUNNING_COMPUTER])
  await act(async () => places[0]!.click())

  expect(Object.values(store.getState().center.tabs)).toContainEqual({ kind: "computer", node: SELF_NODE, name: RUNNING_COMPUTER })
})

function computer(name: string, state: Computer["state"]): Computer {
  return {
    name, id: `cmp_${name}`, image: "dev-ubuntu", image_id: "dev-ubuntu", image_digest: null, state, cpus: 2, memory_mib: 4096, disk_gib: 16, next_start: null, revision: 0, network: "public",
    project: null, created_by: "user", created_ms: 1, used_ms: 2, capabilities: { desktop: false, a11y: false, user: "ubuntu" },
  }
}
