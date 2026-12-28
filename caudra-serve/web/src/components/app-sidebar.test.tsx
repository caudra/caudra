import { afterEach, expect, jest, mock, spyOn, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"
import { renderToStaticMarkup } from "react-dom/server"

import { AppSidebar } from "#web/components/app-sidebar"
import { DrawerToggle, ShellContext, type Shell } from "#web/components/shell"
import { SidebarProvider } from "#web/components/ui/sidebar"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { EVENTS_PATH, type SessionStatus } from "@/events/stream"
import { searchPath, type ListedSession, type SessionPage } from "@/sessions/api"
import { badgeCount, CARD_DELAY_MS, MAX_BADGE, markerLabel } from "#web/sessions/session-rail"
import { ROW_CARD_DELAY_MS } from "#web/sessions/session-row"
import { ALL_PROJECTS, OPEN_BOARD } from "#web/projects/project-tree"
import { NO_WORKTREES, SCOPE as SCOPE_WORDS } from "#web/projects/scope"
import { linkedNode, listing } from "@/chat/machine/fixtures"
import { PLACE_SEPARATOR, projectGroup, worktreeGroup, type Project } from "@/projects/api"
import { activeTab, HOME_TAB, tabId, type TabId } from "@/center/model"
import { worktreeRefOf } from "#web/workbench/use-worktree"
import { appRouter, type AppRouter } from "#web/router"
import { NO_SESSIONS } from "#web/sessions/session-list"
import { RECENT_SHELF, SHELF_CLOSED, SHELF_KEY, SHELF_OPEN } from "#web/sessions/shelves"
import { OVERVIEW } from "#web/spaces/space-pages"
import { summary } from "@/apps/fixture"
import { createAppStore, StoreContext, type AppStore } from "@/store"
import { CAUDRA, CLIENT } from "@/test/spaces"
import { type } from "#web/test/spaces"
import { drag } from "#web/test/touch"
import { AttentionContext } from "#web/attention/context"
import { attentionIndex } from "#web/attention/model"

const APP = "/work/app"
const LISTED: ListedSession = { id: "s1", cwd: APP, title: null, name: "fix the build" }
/** How many sessions the server lists a page at a time. */
const PAGE = 100
const PAST_A_PAGE = PAGE + PAGE / 2
const FIRST_CURSOR = String(PAGE)
const SHOW_MORE_BUTTON = '[data-testid="show-more-sessions"]'
const SCOPE = '[data-testid="scope"]'
const SCOPE_LABEL = '[data-testid="scope-label"]'
const SCOPE_PROJECTS = '[data-testid="scope-projects"]'
const SWITCHER = '[data-testid="scope-switcher"]'
const GRAPH = '[data-testid="scope-graph"]'
const CHOICE = '[data-testid="graph-worktree"]'
const ACTIVITY = '[data-testid="activity"]'
const DRAWER_TOGGLE = '[data-testid="drawer-toggle"]'
const TOGGLE_SIDEBAR = "Toggle Sidebar"
const CLOSE_SIDEBAR = '[aria-label="Close sidebar"]'
const MOBILE_SIDEBAR = '[data-slot="sidebar"][data-mobile="true"]'
const DOCS = "/work/docs"
const MAIN = "main"
const PROJECT: Project = {
  id: "app",
  name: "App",
  root: APP,
  sessions: [],
  worktrees: [{ id: "app", root: APP, branch: MAIN, main: true, sessions: [] }],
}
const TRIAGE = summary({ name: "triage", ui: true })
const SESSION_ROW = '[data-testid="session-row"]'
const SIDEBAR_BUTTONS = '[data-testid="sidebar-buttons"]'
const SETTINGS_BUTTON = '[data-testid="settings"]'
const SESSION_SEARCH = '[data-testid="session-search"]'
const SESSION_RAIL = '[data-testid="session-rail"]'
const RAIL_SESSION = '[data-testid="rail-session"]'
const RAIL_SUBAGENTS = '[data-testid="rail-subagents"]'
const RAIL_SHELLS = '[data-testid="rail-shells"]'
const RAIL_CARD = '[data-testid="rail-card"]'
const SIDEBAR_CONTENT = '[data-testid="sidebar-scroller"]'
const LISTED_SUBAGENTS = 2
const BUSY_SUBAGENTS = MAX_BADGE + 3
const BUSY_SHELLS = 2
/** A session the list has not held. */
const NEW_SESSION = "fresh"
/** How far above the sidebar's list a row lies that it scrolled past. */
const ABOVE_PX = 120
/** How high the groups are that the sidebar lists above its switcher. */
const GROUPS_PX = 200
const SHELL: Shell = {
  openPalette: mock(),
  newSession: mock(),
  openHelp: mock(),
  openDevices: mock(),
  openProviderAccounts: mock(),
  openNodes: mock(), openSettings: mock(),
  openIntegrations: mock(),
  openConnect: mock(),
  openPush: mock(),
  openMessaging: mock(),
  openBudget: mock(),
  openWebhooks: mock(),
  openInbox: mock(),
  openIssues: mock(),
  askRestart: mock(),
}

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  for (const root of mounted.splice(0)) {
    act(() => root.unmount())
  }
  document.body.replaceChildren()
  localStorage.clear()
  mock.clearAllMocks()
})

const listedIn = (prefix: string, index: number): ListedSession => ({
  id: `${prefix}${index}`,
  cwd: APP,
  title: null,
  name: `session ${prefix}${index}`,
})
/** Sessions `from` to `to`, excluded, of the list `prefix` names. */
const run = (prefix: string, from: number, to: number) =>
  Array.from({ length: to - from }, (_, index) => listedIn(prefix, from + index))
const ids = (sessions: ListedSession[]) => sessions.map((session) => session.id)

/** A store whose server is reachable, its chat as `chatConnection` says. */
function onlineStore(chatConnection: "open" | "reconnecting" = "open", respond?: (path: string) => Promise<Response>): AppStore {
  const store = createAppStore({
    fetch: (async (path: string) => (path === EVENTS_PATH ? new Promise(() => undefined) : respond ? respond(path) : Response.json([]))) as unknown as typeof globalThis.fetch,
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  store.setState({ connection: "online", chatConnection })
  return store
}

/** Lets every answer on its way land, and the sidebar render what it says. */
const settle = () => act(() => new Promise<void>((resolve) => setTimeout(resolve, 0)))

const routerAt = (path: string) => appRouter(createMemoryHistory({ initialEntries: [path] }))

function sidebar(store: AppStore, open = true, beside: ReactNode = null, mobileSheet = false, router = routerAt("/")): ReactNode {
  return (
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}>
        <TooltipProvider>
          <SidebarProvider open={open}>
            <ShellContext.Provider value={SHELL}>
              <AppSidebar collapsible={mobileSheet ? "offcanvas" : "none"} />
              {beside}
            </ShellContext.Provider>
          </SidebarProvider>
        </TooltipProvider>
      </StoreContext.Provider>
    </RouterContextProvider>
  )
}

/** Mounts the sidebar, and lists the sessions as the event stream's
 * opening has it. */
function mountSidebar(store: AppStore, open = true, beside: ReactNode = null, mobileSheet = false, router?: AppRouter): HTMLElement {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(sidebar(store, open, beside, mobileSheet, router)))
  void store.getState().refreshSessions()
  return container
}

/** A sidebar that `show` opens, or folds to its rail. */
function foldable(store: AppStore) {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  return { container, show: (open: boolean) => act(() => root.render(sidebar(store, open))) }
}

/** The sidebar's list, with groups of {@link GROUPS_PX} above its switcher. */
function listIn(container: HTMLElement) {
  Object.defineProperty(container.querySelector(SWITCHER)!.closest(".sticky")!.previousElementSibling, "offsetHeight", { value: GROUPS_PX })
  return container.querySelector<HTMLElement>(SIDEBAR_CONTENT)!
}

const scrollTo = (list: HTMLElement, top: number) => act(() => {
  list.scrollTop = top
  list.dispatchEvent(new Event("scroll"))
})

function click(container: HTMLElement, selector: string) {
  const element = container.querySelector(selector)
  expect(element).toBeInstanceOf(HTMLElement)
  act(() => (element as HTMLElement).click())
}

test("global attention stays above both lists and keeps its live count while folded", () => {
  const store = onlineStore()
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  const overview = mock(() => {})
  const visit = mock(() => {})
  function show(count: number) {
    const index = attentionIndex(count ? [{ kind: "review", key: "held", review: "held", count, priority: "waiting" }] : [])
    const view = { ...index, overview, visit, risks: [], status: null, connected: true }
    act(() => root.render(<AttentionContext.Provider value={view}>{sidebar(store)}</AttentionContext.Provider>))
  }
  show(2)
  const section = container.querySelector('[data-testid="needs-you"]')!
  expect(section.previousElementSibling === null).toBe(true)
  click(container, '[data-testid="needs-you-group-held"]')
  expect(visit).toHaveBeenCalledTimes(1)
  const toggle = '[data-testid="needs-you-toggle"]'
  click(container, toggle)
  click(container, SWITCHER)
  show(1)
  expect(section.querySelector(toggle)?.getAttribute("aria-expanded")).toBe("false")
  expect(section.querySelector('[data-testid="needs-you-count"]')?.textContent).toBe("1")
  click(container, '[data-testid="needs-you-open"]')
  expect(overview).toHaveBeenCalledTimes(1)
  show(0)
  expect(container.querySelector('[data-testid="needs-you"]')).toBeNull()
})

async function graphChoices(container: HTMLElement) {
  await act(async () => void container.querySelector(GRAPH)!.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })))
  return [...document.querySelectorAll<HTMLElement>(CHOICE)]
}

const rowIds = (container: HTMLElement) =>
  [...container.querySelectorAll(SESSION_ROW)].map((row) => row.getAttribute("data-session-id"))

/** `sessions`, newest first, served a page at a time as the server serves them. */
function paged(sessions: ListedSession[], size = PAGE) {
  return mock((cursor?: string) => {
    const start = Number(cursor ?? 0)
    const end = start + size
    return Promise.resolve({
      sessions: sessions.slice(start, end),
      nextCursor: end < sessions.length ? String(end) : null,
    })
  })
}

/** A list asked for, answered when the test says. */
interface Asked {
  cursor: string | undefined
  answer: (page: SessionPage) => Promise<void>
}

function deferredLists(store: AppStore): Asked[] {
  const asked: Asked[] = []
  store.setState({
    listSessions: (cursor) =>
      new Promise((resolve) =>
        asked.push({
          cursor,
          answer: async (page) => {
            resolve(page)
            await settle()
          },
        })
      ),
  })
  return asked
}

function sidebarWith(listed: ListedSession[] | null): string {
  const store = createAppStore({
    fetch: async () => Response.json({}),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  const projectTree = listed && listed.map((session) => ({ id: session.id, root: session.cwd, name: session.cwd, worktrees: null, sessions: [] }))
  store.setState({ listed, projectTree })
  // A server render reads the store's initial state; this one renders now.
  store.getInitialState = store.getState
  return renderToStaticMarkup(sidebar(store))
}

test("the sidebar says there are no sessions only once an empty list arrives", () => {
  expect(sidebarWith([])).toContain(NO_SESSIONS)
  for (const listed of [null, [LISTED]]) {
    expect(sidebarWith(listed)).not.toContain(NO_SESSIONS)
  }
  expect(sidebarWith([LISTED])).toContain(LISTED.name)
})

const buttonNames = (container: HTMLElement, within: string) =>
  [...container.querySelectorAll(`${within} button`)].map((button) => button.getAttribute("aria-label") ?? button.textContent)

test("the phone sidebar keeps its brand and close button outside the list, and the button does not drag", async () => {
  const media = spyOn(window, "matchMedia").mockImplementation(query => ({ matches: true, media: query, addEventListener: () => {}, removeEventListener: () => {} }) as unknown as MediaQueryList)
  try {
    const store = onlineStore()
    store.setState({ listSessions: paged([LISTED]), projectTree: [PROJECT] })
    const container = mountSidebar(store, true, <DrawerToggle />, true)
    await settle()
    click(container, DRAWER_TOGGLE)
    await settle()

    const sheet = document.querySelector<HTMLElement>(MOBILE_SIDEBAR)!
    const close = sheet.querySelector<HTMLElement>(CLOSE_SIDEBAR)!
    const header = sheet.querySelector('[data-sidebar="header"]')!
    const content = sheet.querySelector(SIDEBAR_CONTENT)!
    expect(header.querySelector("h1")?.textContent).toBe("Caudra")
    expect(header.contains(close)).toBe(true)
    expect(content.contains(header)).toBe(false)
    expect(content.querySelector(SESSION_ROW)).not.toBeNull()

    await drag([[250, 40], [239, 40], [180, 40], [100, 40]], { target: close })
    expect(sheet.style.transform).toBe("")
    click(sheet, CLOSE_SIDEBAR)
    await settle()
    expect(document.querySelector(MOBILE_SIDEBAR)).toBeNull()
    click(container, DRAWER_TOGGLE)
    await settle()
    const drawer = document.querySelector<HTMLElement>(MOBILE_SIDEBAR)!
    const choices = await graphChoices(drawer)
    expect(choices).toHaveLength(1)
    expect(drawer.isConnected).toBe(true)
    await act(async () => choices[0]!.click())
    expect(document.querySelector(MOBILE_SIDEBAR)).toBeNull()
    expect(activeTab(store.getState().center)).toBe(tabId({ kind: "graph", ...worktreeRefOf(PROJECT.worktrees![0]!) }))
    expect(store.getState().group).toBeNull()
  } finally {
    media.mockRestore()
  }
})

test.each([
  ["open", true],
  ["collapsed to its rail", false],
])("the sidebar %s keeps the page's buttons and its settings in reach", async (_, open) => {
  const railed = !open
  const store = onlineStore()
  store.setState({ listSessions: paged([LISTED]) })
  const container = mountSidebar(store, open)
  await settle()

  expect(buttonNames(container, SIDEBAR_BUTTONS)).toEqual(["Toggle Sidebar", "Search everything", "New session"])
  expect(container.querySelector(SETTINGS_BUTTON)).not.toBeNull()
  expect(container.querySelector(SETTINGS_BUTTON)!.textContent === "").toBe(railed)
  expect(container.querySelector(SESSION_SEARCH) === null).toBe(railed)
  expect(container.querySelector(SESSION_ROW)!.closest(".invisible") !== null).toBe(railed)
  expect(container.querySelector(SESSION_RAIL) !== null).toBe(railed)

  click(container, `${SIDEBAR_BUTTONS} [aria-label="New session"]`)
  expect(SHELL.newSession).toHaveBeenCalledTimes(1)
})

const statusOf = (session: string, state: SessionStatus["state"]): SessionStatus => ({
  session,
  state,
  holder: "server",
  subagents: [],
  more: 0,
})

const subagent = (index: number) => ({ id: `task-${index}`, name: `subagent ${index}`, started_at_ms: 0 })

test("the search box keeps its words while the projects show, and those of a search while the sidebar is a rail", async () => {
  const store = onlineStore("open", async (path) => Response.json(path.startsWith(searchPath()) ? { matches: [], indexing: false } : []))
  const { container, show } = foldable(store)
  const box = () => container.querySelector<HTMLInputElement>(SESSION_SEARCH)!
  show(true)
  await type(box(), "build")
  click(container, SWITCHER)
  click(container, SWITCHER)
  expect(box().value).toBe("build")

  await act(async () => box().form!.requestSubmit())
  show(false)
  show(true)
  expect(box().value).toBe("build")
})

test("the switcher and the search box stay where they are while what shows below them changes, and the sessions come back to where they were", async () => {
  const store = onlineStore("open", async (path) => Response.json(path.startsWith(searchPath()) ? { matches: [], indexing: false } : []))
  store.setState({ listSessions: paged([LISTED]), projectTree: [PROJECT], pickProject: (group) => store.setState({ group }) })
  const { container, show } = foldable(store)
  show(true)
  const list = listIn(container)

  scrollTo(list, 300)
  click(container, SWITCHER)
  expect(list.scrollTop).toBe(GROUPS_PX)
  scrollTo(list, 120)
  click(container, SWITCHER)
  expect(list.scrollTop).toBe(300)
  show(false)
  scrollTo(list, 0)
  show(true)
  expect(list.scrollTop).toBe(300)

  const box = container.querySelector<HTMLInputElement>(SESSION_SEARCH)!
  for (const words of ["build", "test", ""]) {
    await type(box, words)
    scrollTo(list, 300)
    await act(async () => box.form!.requestSubmit())
    expect(list.scrollTop).toBe(GROUPS_PX)
  }

  scrollTo(list, 120)
  click(container, SWITCHER)
  expect(list.scrollTop).toBe(120)
  scrollTo(list, 160)
  click(container, `${SCOPE_PROJECTS} [data-testid="project"]`)
  expect(list.scrollTop).toBe(160)

  for (const next of [{ space: CLIENT }, { search: { words: "test", matches: [], indexing: false, error: null } }, { space: CAUDRA }, { group: null }]) {
    scrollTo(list, 300)
    act(() => store.setState(next))
    expect(list.scrollTop).toBe(GROUPS_PX)
  }
})

test("the sidebar opens from its rail where it was, or where a session opened meanwhile shows", async () => {
  const busy = listedIn("busy", 0)
  const pinned = { ...listedIn("pinned", 0), pinned: true, pinOrder: 1 }
  const store = onlineStore()
  store.setState({ listSessions: paged([busy, pinned]), statuses: { [busy.id]: statusOf(busy.id, "working") }, activeSessionId: busy.id })
  const { container, show } = foldable(store)
  show(true)
  await act(() => store.getState().refreshSessions())
  const list = listIn(container)
  list.style.overflowY = "auto"
  Object.defineProperty(list, "scrollHeight", { value: 900 })
  const boxes = spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
    return new DOMRect(0, this.matches(SESSION_ROW) ? -ABOVE_PX : 0, 200, 28)
  })

  try {
    scrollTo(list, 300)
    show(false)
    show(true)
    expect(list.scrollTop).toBe(300)
    show(false)
    act(() => store.setState({ activeSessionId: pinned.id }))
    show(true)
    expect(list.scrollTop).toBe(300 - ABOVE_PX)
  } finally {
    boxes.mockRestore()
  }
})

test("the rail marks what needs you, what works, the pins and what finished unseen, and opens a session", async () => {
  const pinned = { ...listedIn("pinned", 0), pinned: true, pinOrder: 1 }
  const asks = listedIn("asks", 0)
  const done = listedIn("done", 0)
  const busy = listedIn("busy", 0)
  const store = onlineStore()
  const open = mock()
  store.setState({
    listSessions: paged([busy, listedIn("idle", 0), done, pinned, asks]),
    statuses: {
      [asks.id]: statusOf(asks.id, { blocked: "permission" }),
      [busy.id]: {
        ...statusOf(busy.id, "working"),
        subagents: Array.from({ length: LISTED_SUBAGENTS }, (_, index) => subagent(index)),
        more: BUSY_SUBAGENTS - LISTED_SUBAGENTS,
        shells: BUSY_SHELLS,
      },
    },
    unseenSessions: { [done.id]: true },
    activeSessionId: pinned.id,
    open,
  })
  const container = mountSidebar(store, false)
  await settle()

  const markers = [...container.querySelectorAll<HTMLElement>(`${SESSION_RAIL} ${RAIL_SESSION}`)]
  expect(markers.map((marker) => [marker.dataset.sessionId, marker.dataset.attention, marker.dataset.active])).toEqual([
    [asks.id, "approval", "false"],
    [busy.id, "working", "false"],
    [pinned.id, undefined, "true"],
    [done.id, "unseen", "false"],
  ])
  expect(markers[0]!.getAttribute("aria-label")).toBe(markerLabel(asks.name, "approval"))
  expect(markers[1]!.getAttribute("aria-label")).toBe(markerLabel(busy.name, "working", BUSY_SUBAGENTS, BUSY_SHELLS))
  expect(markers.map((marker) => marker.querySelector(RAIL_SUBAGENTS)?.textContent)).toEqual([undefined, `${MAX_BADGE}+`, undefined, undefined])
  expect(markers.map((marker) => marker.querySelector(RAIL_SHELLS) !== null)).toEqual([false, true, false, false])

  act(() => markers[3]!.click())
  expect(open).toHaveBeenCalledWith(done)
})

test("the rail marks the open session last when it rests in Recent, so it always shows where the page is", async () => {
  const resting = listedIn("resting", 0)
  const store = onlineStore()
  store.setState({ listSessions: paged([LISTED, resting]), activeSessionId: resting.id })
  const container = mountSidebar(store, false)
  await settle()

  const markers = [...container.querySelectorAll<HTMLElement>(`${SESSION_RAIL} ${RAIL_SESSION}`)]
  expect(markers.map((marker) => [marker.dataset.sessionId, marker.closest<HTMLElement>("[data-section]")?.dataset.section])).toEqual([
    [resting.id, "open"],
  ])
})

test("the rail marks a session that works outside the listed rows, and not one that rests there", async () => {
  const busy = listedIn("busy", 0)
  const resting = listedIn("resting", 0)
  const store = onlineStore()
  store.setState({
    listSessions: paged([LISTED]),
    known: { [busy.id]: busy, [resting.id]: resting },
    statuses: { [busy.id]: statusOf(busy.id, "working"), [resting.id]: statusOf(resting.id, "idle") },
  })
  const container = mountSidebar(store, false)
  await settle()

  const markers = [...container.querySelectorAll<HTMLElement>(`${SESSION_RAIL} ${RAIL_SESSION}`)]
  expect(markers.map((marker) => [marker.dataset.sessionId, marker.dataset.attention])).toEqual([[busy.id, "working"]])
})

test("focusing a marker opens its card, and Escape closes it", async () => {
  const asks = listedIn("asks", 0)
  const store = onlineStore()
  store.setState({ listSessions: paged([asks]), statuses: { [asks.id]: statusOf(asks.id, { blocked: "permission" }) } })
  const container = mountSidebar(store, false)
  await settle()
  const marker = container.querySelector<HTMLElement>(`${SESSION_RAIL} ${RAIL_SESSION}`)!
  jest.useFakeTimers()
  try {
    act(() => marker.focus())
    act(() => jest.advanceTimersByTime(CARD_DELAY_MS))
    const opened = document.querySelector(RAIL_CARD)?.textContent

    act(() => {
      document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }))
    })

    expect(opened).toContain(asks.name)
    expect(document.querySelector(RAIL_CARD)).toBeNull()
    expect(document.activeElement).toBe(marker)
  } finally {
    jest.useRealTimers()
  }
})

test("one row's card shows at a time, and scrolling, leaving the list or the window closes it", async () => {
  const other: ListedSession = { id: "s2", cwd: APP, title: null, name: "write the notes" }
  const store = onlineStore()
  store.setState({ listSessions: paged([LISTED, other]) })
  const container = mountSidebar(store)
  await settle()
  const row = (id: string) => container.querySelector<HTMLElement>(`${SESSION_ROW}[data-session-id="${id}"]`)!
  const list = container.querySelector<HTMLElement>(SIDEBAR_CONTENT)!.parentElement!
  const cards = () => [...document.querySelectorAll(RAIL_CARD)].map((card) => card.textContent)
  expect(container.querySelector(`${SESSION_ROW}[title], ${SESSION_ROW} [title]`)).toBeNull()
  jest.useFakeTimers()
  try {
    const hover = (id: string) =>
      act(() => {
        row(id).dispatchEvent(new PointerEvent("pointerover", { bubbles: true, pointerType: "mouse" }))
        jest.advanceTimersByTime(ROW_CARD_DELAY_MS)
      })

    hover(LISTED.id)
    expect(cards()).toEqual([expect.stringContaining(LISTED.name)])
    hover(other.id)
    expect(cards()).toEqual([expect.stringContaining(other.name)])

    act(() => list.querySelector(SIDEBAR_CONTENT)!.dispatchEvent(new Event("scroll")))
    expect(cards()).toEqual([])

    hover(LISTED.id)
    act(() => list.dispatchEvent(new PointerEvent("pointerout", { bubbles: true, pointerType: "mouse", relatedTarget: document.body })))
    expect(cards()).toEqual([])

    hover(LISTED.id)
    act(() => window.dispatchEvent(new Event("blur")))
    expect(cards()).toEqual([])
  } finally {
    jest.useRealTimers()
  }
})

test("a row's card stays while the pointer moves over the row or the card, and closes once it moves anywhere else or the row loses the focus", async () => {
  const store = onlineStore()
  store.setState({ listSessions: paged([LISTED]) })
  const container = mountSidebar(store)
  await settle()
  const row = container.querySelector<HTMLElement>(`${SESSION_ROW}[data-session-id="${LISTED.id}"]`)!
  const card = () => document.querySelector<HTMLElement>(RAIL_CARD)
  const move = (target: Element, buttons = 0) =>
    act(() => void target.dispatchEvent(new PointerEvent("pointermove", { bubbles: true, pointerType: "mouse", buttons })))
  jest.useFakeTimers()
  try {
    act(() => {
      row.dispatchEvent(new PointerEvent("pointerover", { bubbles: true, pointerType: "mouse" }))
      jest.advanceTimersByTime(ROW_CARD_DELAY_MS)
    })
    move(row)
    move(card()!)
    move(document.body, 1)
    expect(card()).not.toBeNull()

    move(document.body)
    expect(card()).toBeNull()

    act(() => {
      row.focus()
      jest.advanceTimersByTime(ROW_CARD_DELAY_MS)
    })
    expect(card()).not.toBeNull()
    act(() => row.blur())
    expect(card()).toBeNull()
  } finally {
    jest.useRealTimers()
  }
})

test.each([
  ["a rail marker", false, `${SESSION_RAIL} ${RAIL_SESSION}`],
  ["the open session under a folded Recent", true, `details[data-section="${RECENT_SHELF}"] + * ${SESSION_ROW}`],
])("%s opens one card, which stays while the pointer moves over it, although the list holds a hidden row of that session", async (_, open, selector) => {
  localStorage.setItem(`${SHELF_KEY}${RECENT_SHELF}`, SHELF_CLOSED)
  const store = onlineStore()
  store.setState({ listSessions: paged([LISTED]), activeSessionId: LISTED.id })
  const container = mountSidebar(store, open)
  await settle()
  const shown = container.querySelector<HTMLElement>(selector)!
  const cards = () => document.querySelectorAll(RAIL_CARD).length
  jest.useFakeTimers()
  try {
    act(() => {
      shown.dispatchEvent(new PointerEvent("pointerover", { bubbles: true, pointerType: "mouse" }))
      jest.advanceTimersByTime(Math.max(CARD_DELAY_MS, ROW_CARD_DELAY_MS))
    })
    const opened = cards()
    act(() => void shown.dispatchEvent(new PointerEvent("pointermove", { bubbles: true, pointerType: "mouse" })))
    expect([opened, cards()]).toEqual([1, 1])
  } finally {
    jest.useRealTimers()
  }
})

test.each([
  [1, "1"],
  [MAX_BADGE, String(MAX_BADGE)],
  [MAX_BADGE + 1, `${MAX_BADGE}+`],
])("the badge counts %d subagents as %s", (subagents, shown) => {
  expect(badgeCount(subagents)).toBe(shown)
})

test.each([
  ["nothing", null, 0, null, "build", null, "fix"],
  ["a status", "working", 0, null, "build", null, "fix · Working"],
  ["a session that plans", "working", 0, null, "plan", null, "fix · Planning"],
  ["what it runs", "working", 1, 1, "build", null, "fix · Working, 1 subagent, 1 shell running"],
  ["no shells", null, 3, 0, "build", null, "fix · 3 subagents"],
  ["its space alone", null, 0, null, "build", "Work", "fix · Work"],
  ["its space before what it does", "working", 1, null, "build", "Work", "fix · Work · Working, 1 subagent"],
] as const)("a marker's label tells %s", (_, pill, subagents, shells, mode, space, label) => {
  expect(markerLabel("fix", pill, subagents, shells, mode, space)).toBe(label)
})

test("folding a busy project keeps the open graph and pages only the selected worktree", async () => {
  const worktrees = Array.from({ length: 20 }, (_, index) => ({
    id: `tree-${index}`, root: `${APP}-${index}`, main: false, branch: `topic/${index}`, sessions: [],
  }))
  const selected = worktrees.at(-1)!
  const group = worktreeGroup(selected)
  const sessions = run("many", 0, 501).map(session => ({ ...session, cwd: selected.root }))
  const size = 10
  const page = paged(sessions, size)
  const requests: string[] = []
  const store = onlineStore("open", async path => {
    const [route, query] = path.split("?")
    if (!route!.endsWith("/sessions")) return Response.json([])
    requests.push(path)
    return Response.json(await page(new URLSearchParams(query).get("cursor") ?? undefined))
  })
  const listSessions = paged([])
  localStorage.setItem(`${SHELF_KEY}${RECENT_SHELF}`, SHELF_OPEN)
  store.setState({ projectTree: [{ ...PROJECT, worktrees }], group, listSessions })
  const container = mountSidebar(store)
  await settle()
  const first = container.querySelector(SESSION_ROW)
  expect(container.querySelectorAll('[data-testid="worktree"]')).toHaveLength(worktrees.length)
  expect(requests).toEqual([group.sessions])
  expect(rowIds(container)).toEqual(ids(sessions.slice(0, size)))
  click(container, SHOW_MORE_BUTTON)
  await settle()
  expect(container.querySelector(SWITCHER)?.getAttribute("aria-expanded")).toBe("false")
  expect(container.querySelector(SCOPE_PROJECTS)?.closest("[hidden]")).not.toBeNull()
  expect(container.querySelector(SCOPE_LABEL)?.textContent).toContain(selected.branch)
  click(container, GRAPH)
  click(container, SWITCHER)
  expect(container.querySelector(SWITCHER)?.getAttribute("aria-expanded")).toBe("true")
  expect(container.querySelector(SWITCHER)?.getAttribute("aria-controls")).toBe(container.querySelector(SCOPE_PROJECTS)?.id)
  expect(first?.closest("[hidden]")).not.toBeNull()
  const layout = store.getState().center
  expect(activeTab(layout)).toBe(tabId({ kind: "graph", ...worktreeRefOf(selected) }))
  click(container, '[data-testid="fold-project"]')
  expect(container.querySelector('[data-testid="worktree"]')).toBeNull()
  expect(store.getState().center).toBe(layout)
  click(container, '[data-testid="fold-project"]')
  await settle()
  expect(store.getState().group).toEqual(group)
  expect(store.getState().center).toBe(layout)
  expect(container.querySelector(SESSION_ROW)).toBe(first)
  expect(rowIds(container)).toEqual(ids(sessions.slice(0, size * 2)))
  expect(listSessions).not.toHaveBeenCalled()
  expect(requests).toEqual([group.sessions, `${group.sessions}?cursor=${size}`])
})

test("All projects distinguishes matching worktrees without fetching or picking a project", async () => {
  const requests: string[] = []
  const store = onlineStore("open", async path => {
    requests.push(path)
    return Response.json([])
  })
  const machine = linkedNode()
  const tree = { ...PROJECT.worktrees![0]!, node: machine.id }
  const remote = { ...PROJECT, node: machine.id, worktrees: [tree] }
  store.setState({ listSessions: paged([]), projectTree: [PROJECT], refreshNodes: async () => {}, nodeListing: listing(machine), nodeProjects: { [machine.id]: [remote] } })
  const container = mountSidebar(store)
  await settle()
  const choices = await graphChoices(container)
  expect(choices).toHaveLength(2)
  expect(choices[1]?.textContent).toContain(machine.label)
  act(() => store.setState({ nodeListing: listing({ ...machine, online: false }) }))
  expect(choices[1]?.getAttribute("aria-disabled")).toBe("true")
  act(() => store.setState({ nodeListing: listing(machine) }))
  await act(async () => choices[1]!.click())
  expect(activeTab(store.getState().center)).toBe(tabId({ kind: "graph", ...worktreeRefOf(tree) }))
  expect(store.getState().group).toBeNull()
  expect(requests.filter(path => path.endsWith("/projects"))).toEqual([])
})

test("Graph explains an empty list and stays visible offline", async () => {
  const store = onlineStore()
  store.setState({ listSessions: paged([]), projectTree: [] })
  const container = mountSidebar(store)
  await settle()
  expect(await graphChoices(container)).toHaveLength(0)
  expect(document.querySelector('[role="menu"]')?.textContent).toContain(NO_WORKTREES)
  act(() => store.setState({ connection: "unreachable" }))
  expect(container.querySelector<HTMLButtonElement>(GRAPH)?.disabled).toBe(true)
})

test("a lone checkout's row picks its project, and Graph opens that checkout without a menu", async () => {
  const store = onlineStore()
  store.setState({ listSessions: paged([LISTED]), projectTree: [PROJECT], pickProject: group => store.setState({ group }) })
  const container = mountSidebar(store)
  await settle()
  click(container, SWITCHER)
  expect(container.querySelector(`${SCOPE_PROJECTS} [data-testid="worktree"]`)).toBeNull()
  click(container, `${SCOPE_PROJECTS} [data-testid="project"]`)
  await settle()
  expect(store.getState().group).toEqual(projectGroup(PROJECT))
  click(container, GRAPH)
  expect(document.querySelector('[role="menu"]')).toBeNull()
  expect(activeTab(store.getState().center)).toBe(tabId({ kind: "graph", ...worktreeRefOf(PROJECT.worktrees![0]!) }))
})

test("the inline navigator keeps one scoped list, and Graph and Overview reuse the selected worktree's tabs", async () => {
  const store = onlineStore()
  const linked = { id: "linked", root: DOCS, main: false, branch: "docs", sessions: [] }
  const project = { ...PROJECT, worktrees: [...PROJECT.worktrees!, linked] }
  const chatIn = mock(async (_group: ReturnType<typeof worktreeGroup>) => {})
  store.setState({ listSessions: paged([LISTED]), projectTree: [project], chatIn, pickProject: group => store.setState({ group }) })
  const container = mountSidebar(store)
  await settle()
  expect(container.querySelector(SCOPE_LABEL)).toBeNull()
  expect(container.querySelector(GRAPH)?.textContent).toBe("Graph")
  click(container, SWITCHER)
  click(container, `${SCOPE_PROJECTS} [data-testid="project"]`)
  expect(document.activeElement === container.querySelector(SWITCHER)).toBe(true)
  await settle()
  expect(store.getState().group).toEqual(projectGroup(PROJECT))
  const choices = await graphChoices(container)
  expect(choices).toHaveLength(2)
  await act(async () => choices[1]!.click())
  const graphId = tabId({ kind: "graph", ...worktreeRefOf(linked) })
  expect(activeTab(store.getState().center)).toBe(graphId)
  expect(store.getState().group).toEqual(projectGroup(PROJECT))
  click(container, SWITCHER)
  click(container, `${SCOPE_PROJECTS} [data-testid="worktree"] button[title="${DOCS}"]`)
  expect(container.querySelector(SWITCHER)?.getAttribute("aria-expanded")).toBe("false")
  await settle()
  expect(container.querySelectorAll(SIDEBAR_CONTENT)).toHaveLength(1)
  expect(container.querySelector(SCOPE_LABEL)?.textContent).toBe(`${PROJECT.name}${PLACE_SEPARATOR}${linked.branch}`)
  expect(buttonNames(container, '[data-testid="active-scope"]')).toEqual([`Switch project or worktree. ${SCOPE_WORDS} ${PROJECT.name}${PLACE_SEPARATOR}${linked.branch}`, "Graph"])
  const docsRow = container.querySelector(`${SCOPE_PROJECTS} button[title="${DOCS}"]`)!.closest('[data-testid="worktree"]')!
  act(() => docsRow.querySelector<HTMLElement>('[data-testid="worktree-new-chat"]')!.click())
  expect(chatIn).toHaveBeenCalledWith(worktreeGroup(linked))
  click(container, GRAPH)
  expect(activeTab(store.getState().center)).toBe(graphId)
  click(container, '[data-testid="scope-overview"]')
  expect(activeTab(store.getState().center)).toBe(HOME_TAB)
  click(container, GRAPH)
  expect(Object.keys(store.getState().center.tabs).sort()).toEqual([HOME_TAB, graphId].sort())
})

const pressKey = (element: Element, key: string) => act(async () => void element.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true })))

test.each<[string, TabId, (container: HTMLElement) => Promise<void>]>([
  ["Graph", tabId({ kind: "graph", ...worktreeRefOf(PROJECT.worktrees![0]!) }), async (container) => click(container, GRAPH)],
  ["Overview", HOME_TAB, async (container) => click(container, '[data-testid="scope-overview"]')],
  ["Open board", tabId({ kind: "board", ...worktreeRefOf(PROJECT.worktrees![0]!) }), async (container) => {
    click(container, SWITCHER)
    await pressKey(container.querySelector('[data-testid="project-actions"]')!, "ArrowDown")
    act(() => [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(({ textContent }) => textContent === OPEN_BOARD)!.click())
  }],
  ["an app", tabId({ kind: "app", app: TRIAGE.name }), async (container) => {
    await pressKey(container.querySelector('[data-testid="apps-launcher"]')!, "ArrowDown")
    click(document.body, '[data-testid="apps-list-item"]')
  }],
])("%s opens its tab in place of the page of a space", async (_, tab, open) => {
  const store = onlineStore()
  store.setState({ listSessions: paged([LISTED]), projectTree: [PROJECT], group: projectGroup(PROJECT), appsListing: [TRIAGE] })
  const router = routerAt(OVERVIEW)
  const container = mountSidebar(store, true, null, false, router)
  await settle()

  await open(container)

  expect([activeTab(store.getState().center), router.history.location.pathname]).toEqual([tab, "/"])
})

test.each([
  ["open", true],
  ["collapsed to its rail", false],
])("the sidebar %s says which project is picked, and still shows what works outside it", async (_, open) => {
  const busy = { ...listedIn("busy", 0), cwd: DOCS }
  const store = onlineStore()
  store.setState({
    listSessions: paged([LISTED]),
    projectTree: [PROJECT],
    pickProject: (group) => store.setState({ group }),
    known: { [busy.id]: busy },
    statuses: { [busy.id]: statusOf(busy.id, "working") },
  })
  const container = mountSidebar(store, open)
  await settle()
  const scope = () => container.querySelector(open ? SWITCHER : SCOPE)!
  expect(scope().getAttribute("aria-label")).toContain(`${SCOPE_WORDS} ${ALL_PROJECTS}`)

  act(() => store.getState().pickProject(projectGroup(PROJECT)))
  await settle()

  expect(scope().getAttribute("aria-label")).toEndWith(`${SCOPE_WORDS} ${PROJECT.name}${PLACE_SEPARATOR}${MAIN}`)
  expect(container.querySelector(`${open ? SESSION_ROW : RAIL_SESSION}[data-session-id="${busy.id}"]`)?.getAttribute("data-attention")).toBe("working")
})

test("the drawer's toggle marks what the sessions in the drawer do, but the open one, and keeps its name", async () => {
  const asks = listedIn("asks", 0)
  const busy = { ...listedIn("busy", 0), cwd: DOCS }
  const opened = listedIn("opened", 0)
  const store = onlineStore()
  store.setState({
    listSessions: paged([asks, opened]),
    known: { [busy.id]: busy },
    statuses: {
      [asks.id]: statusOf(asks.id, { blocked: "permission" }),
      [busy.id]: { ...statusOf(busy.id, "working"), more: LISTED_SUBAGENTS },
      [opened.id]: { ...statusOf(opened.id, "working"), more: BUSY_SUBAGENTS },
    },
    activeSessionId: opened.id,
  })
  const container = mountSidebar(store, true, <DrawerToggle />)
  await settle()
  const toggle = container.querySelector<HTMLElement>(DRAWER_TOGGLE)!
  const described = () => document.getElementById(toggle.getAttribute("aria-describedby") ?? "")?.textContent

  expect(toggle.getAttribute("aria-label")).toBe(TOGGLE_SIDEBAR)
  expect(toggle.querySelector(ACTIVITY)?.getAttribute("data-attention")).toBe("approval")
  expect(described()).toBe(`Approval, ${LISTED_SUBAGENTS} subagents`)

  act(() => store.setState({ statuses: {} }))

  expect(toggle.querySelector(ACTIVITY)).toBeNull()
  expect(toggle.hasAttribute("aria-describedby")).toBe(false)
})

test("Show more keeps the pages it found when the open session is on the second", async () => {
  const sessions = run("p", 0, PAST_A_PAGE)
  const store = onlineStore()
  const listSessions = paged(sessions)
  store.setState({ listSessions, activeSessionId: sessions[PAGE + 1]!.id })
  localStorage.setItem(`${SHELF_KEY}${RECENT_SHELF}`, SHELF_OPEN)
  const container = mountSidebar(store)
  await settle()

  click(container, SHOW_MORE_BUTTON)
  await settle()
  await settle()

  expect(listSessions.mock.calls).toEqual([[undefined], [FIRST_CURSOR]])
  expect(rowIds(container)).toEqual(ids(sessions))
})

test("opening a session the list does not hold lists again", async () => {
  const store = onlineStore()
  const listSessions = paged([LISTED])
  store.setState({ listSessions })
  mountSidebar(store)
  await settle()

  act(() => store.setState({ activeSessionId: NEW_SESSION }))
  await settle()

  expect(listSessions.mock.calls).toEqual([[undefined], [undefined]])
})

const listAgain: [string, "open" | "reconnecting", (store: AppStore) => void][] = [
  ["the sidebar", "open", (store) => void store.getState().refreshSessions()],
]

test.each(listAgain)("a page asked for before %s lists again leaves the new list as it is", async (_, chat, again) => {
  const store = onlineStore(chat)
  const asked = deferredLists(store)
  const container = mountSidebar(store)
  await asked[0]!.answer({ sessions: run("a", 0, PAGE), nextCursor: FIRST_CURSOR })

  click(container, SHOW_MORE_BUTTON)
  again(store)
  const [, page, list] = asked
  await list!.answer({ sessions: run("b", 0, PAGE), nextCursor: FIRST_CURSOR })
  await page!.answer({ sessions: run("a", PAGE, PAST_A_PAGE), nextCursor: null })

  expect(page!.cursor).toBe(FIRST_CURSOR)
  expect(rowIds(container)).toEqual(ids(run("b", 0, PAGE)))
  expect(container.querySelector(SHOW_MORE_BUTTON)).not.toBeNull()
})

test.each(listAgain)("Show more while %s lists again asks for nothing until the new list shows", async (_, chat, again) => {
  const store = onlineStore(chat)
  const asked = deferredLists(store)
  const container = mountSidebar(store)
  await asked[0]!.answer({ sessions: run("a", 0, PAGE), nextCursor: FIRST_CURSOR })

  again(store)
  click(container, SHOW_MORE_BUTTON)
  const [, list, page] = asked
  await list!.answer({ sessions: run("b", 0, PAGE), nextCursor: FIRST_CURSOR })
  await page?.answer({ sessions: run("a", PAGE, PAST_A_PAGE), nextCursor: null })

  expect(asked).toHaveLength(2)
  expect(rowIds(container)).toEqual(ids(run("b", 0, PAGE)))
})

test("a page that starts with sessions already listed adds only the new ones", async () => {
  const store = onlineStore()
  const asked = deferredLists(store)
  const container = mountSidebar(store)
  await asked[0]!.answer({ sessions: run("a", 0, PAGE), nextCursor: FIRST_CURSOR })

  click(container, SHOW_MORE_BUTTON)
  await asked[1]!.answer({ sessions: run("a", PAGE - 1, PAST_A_PAGE), nextCursor: null })

  expect(rowIds(container)).toEqual(ids(run("a", 0, PAST_A_PAGE)))
})
