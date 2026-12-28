import { afterEach, expect, jest, mock, spyOn, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act, Profiler, StrictMode, type ReactNode } from "react"
import { createRoot, type Root } from "react-dom/client"
import { renderToStaticMarkup } from "react-dom/server"

import { BTW_CLARIFY_FEATURE, type AskedQuestion } from "@/acp/controls"
import type { ChatPlacement } from "@/center/model"
import { AttentionSeat } from "#web/chat/attention-seat"
import { emptySession } from "@/chat/reducer"
import type { Ask } from "@/chat/types"
import { APP_TITLE, documentTitle } from "#web/lib/document-title"
import { SidebarProvider } from "#web/components/ui/sidebar"
import { LONG_PRESS_MS } from "#web/lib/long-press"
import { SELF_NODE } from "@/lib/node"
import { testNodeId } from "@/test/ids"
import { undoHistory } from "@/lib/undo"
import { PLACE_SEPARATOR, projectGroup, type Project, type SessionGroup } from "@/projects/api"
import { appRouter } from "#web/router"
import {
  heldPath,
  searchPath,
  type ListedSession,
  type SessionMatch,
  type SessionPage,
} from "@/sessions/api"
import { NeedsYou, WorkingEverywhere } from "#web/sessions/across-spaces"
import { ATTENTION_LABELS, planSteps, type Organized } from "@/sessions/organization"
import {
  INDEXING,
  NO_SESSIONS,
  noMatches,
  SEARCH_LABEL,
  SelectionBar,
  SessionList,
  SHOW_MORE,
  SidebarScroller,
} from "#web/sessions/session-list"
import { deleteItemLabel, HELD_IN_TERMINAL } from "#web/sessions/delete-sessions"
import { selectedLabel } from "#web/sessions/selection"
import { OPEN_BESIDE, OPEN_IN_CHAT_TAB } from "#web/sessions/session-actions"
import { RENAME_KEY } from "#web/sessions/rename-form"
import { ARCHIVE, ARCHIVE_KEY, MODE_TONES, PIN_DRAG_TYPE } from "#web/sessions/session-row"
import { NOT_LISTED, useActiveOutside, useOrganized } from "@/sessions/use-organized"
import { IN_TERMINAL, moreSubagents, shellsLabel, STOPPING, subagentsLabel } from "#web/status/session-status"
import type { ChatTarget } from "@/chat/reveal"
import type { SessionStatus } from "@/events/stream"
import { createAppStore, GROUP_KEY, SESSIONS_SETTLE_MS, StoreContext, type AppStore, type TokenStorage } from "@/store"
import type { SocketTarget } from "@/nodes/routing"
import { TEST_SPACES } from "@/test/spaces"
import { SEAT_SESSION, seatSession } from "#web/test/seat"
import { hold, lift, tap, type At } from "#web/test/touch"

const HELD_PATH = heldPath()
const TITLE_INPUT = 'input[aria-label="Session title"]'
const WAITING_QUESTION: AskedQuestion = { question: "Which region?", header: "Region", options: [{ label: "eu", description: "" }], multiple: false, optional: false, default: [] }
const SEARCH_PATH = searchPath()

const APP = "/work/app"
const DOCS = "/work/docs"
/** Saved through a link to `APP`, which the server groups under it. */
const LINKED_APP = "/links/app"
const APP_GROUP: SessionGroup = { root: APP, sessions: "/api/n/self/worktrees/app/sessions" }
const ORIGIN = "http://serve.test"
/** One session in each of the three directories the group holds. */
const SHOWN_GROUPED = 3
const HOLDER_PID = 4242
const UNMATCHED = "zebra"
const SEARCH_FAILED = "the search index is busy"
const SERVER_ERROR = 503
/** How many sessions the server lists a page at a time. */
const PAGE = 100
const PAST_A_PAGE = PAGE + PAGE / 2
/** A session id an object's prototype answers to, held by nobody. */
const PROTOTYPE_KEY = "constructor"
const SHOW_MORE_BUTTON = '[data-testid="show-more-sessions"]'
const SESSION_ROW = '[data-testid="session-row"]'
const ONE_NEEDS = "(1) Caudra"
const LOAD_TURNS = 50
const MATCH_ROW = '[data-testid="match"]'
const GROUP_LABEL = '[data-sidebar="group-label"]'
const OTHER_NODE = testNodeId("other_node")
const OTHER_INSTANCE = "tui-1"
const MIDDLE = 1
const MAIN_GROUP = "main"
const MENU_ITEM = '[role="menuitem"]'
const MENU = '[role="menu"]'
const CONFIRM_DELETE = '[data-testid="confirm-delete-session"]'
const AT: At = [60, 40]
const UNLOADED_ACTIONS = "unloaded-actions"
const ACTIONS_BUTTON = '[aria-label^="Actions for "]'
const HELD_TITLE = "Fix the flaky test"
const KNOWN_TITLE = "Rename foo to bar"
const OPEN_TITLE = "Port the parser"
const LIST_BOX = { width: 240, height: 400 }
const ROW_BELOW_PX = 30
/** How much of a list the rows cover that stay at its top. */
const COVERED_PX = 100
const ROW_HEIGHT_PX = 48

const listedIn = (id: string, cwd: string): ListedSession => ({
  id,
  cwd,
  title: null,
  name: `session ${id}`,
})
/** A pin keeps its place, and its row says everything, whatever its session does. */
const pinnedIn = (id: string, cwd: string): ListedSession => ({ ...listedIn(id, cwd), pinned: true })
/** Newest first, as the server lists them. */
const NEWEST_FIRST = [listedIn("s3", DOCS), listedIn("s2", APP), listedIn("s1", DOCS)]
const onePage = (sessions: ListedSession[]): SessionPage => ({ sessions, nextCursor: null })
const MATCH: SessionMatch = {
  id: "s2",
  title: "Fix the build",
  cwd: APP,
  time: "2026-10-24T10:00:00Z",
  snippet: [
    { text: "the ", matched: false },
    { text: "build", matched: true },
  ],
}

type Answer = (path: string, init?: RequestInit) => Response
type ListSessions = (cursor?: string) => Promise<SessionPage>
type SetTimeout = (run: () => void, ms: number) => () => void

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}

globalThis.IS_REACT_ACT_ENVIRONMENT = true
const mounted: Root[] = []

afterEach(() => {
  jest.useRealTimers()
  localStorage.clear()
  for (const root of mounted.splice(0)) {
    act(() => root.unmount())
  }
  document.body.replaceChildren()
})

/** A storage that outlives a store, as the browser's outlives a page. */
function browserStorage(): TokenStorage {
  const saved = new Map<string, string>()
  return {
    getItem: (key) => saved.get(key) ?? null,
    setItem: (key, value) => void saved.set(key, value),
    removeItem: (key) => void saved.delete(key),
  }
}

const NO_STORAGE: TokenStorage = { getItem: () => null, setItem: () => undefined, removeItem: () => undefined }

function sessionsStore(
  answer: Answer,
  listSessions: ListSessions,
  setTimeout: SetTimeout = () => () => undefined,
  storage = NO_STORAGE,
  tabStorage?: TokenStorage
) {
  const fetched: string[] = []
  const store = createAppStore({
    fetch: (async (path: string, init?: RequestInit) => {
      fetched.push(path)
      return answer(path, init)
    }) as typeof globalThis.fetch,
    storage,
    tabStorage,
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout,
  })
  store.setState({ listSessions })
  return { store, fetched }
}

function answering(matches: SessionMatch[] = []): Answer {
  return (path) =>
    Response.json(path === HELD_PATH ? [{ id: "s2", pid: HOLDER_PID }] : { matches, indexing: false })
}

const heldAnswer = answering()

/** Every list of sessions the sidebar holds. */
const LISTS = (
  <SidebarScroller>
    <NeedsYou />
    <WorkingEverywhere />
    <SelectionBar />
    <SessionList />
  </SidebarScroller>
)

function withStore(store: AppStore, node: ReactNode) {
  return (
    <RouterContextProvider router={appRouter(createMemoryHistory({ initialEntries: ["/"] }))}>
      <StoreContext.Provider value={store}>
        <SidebarProvider>{node}</SidebarProvider>
      </StoreContext.Provider>
    </RouterContextProvider>
  )
}

function sessionList(store: AppStore): string {
  store.getInitialState = store.getState
  return renderToStaticMarkup(withStore(store, LISTS))
}

function mount(store: AppStore, node: ReactNode): HTMLElement {
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  act(() => root.render(withStore(store, node)))
  return container
}

function click(element: Element | null) {
  expect(element).toBeInstanceOf(HTMLElement)
  act(() => (element as HTMLElement).click())
}

/** `count` sessions the server groups under `APP_GROUP`, at its root, in a
 * directory below it, and saved through a link to it, newest first, served
 * a page at a time from its sessions path. */
function groupedUnderApp(count: number) {
  const cwds = [APP, `${APP}/src`, LINKED_APP]
  const sessions = Array.from({ length: count }, (_, index) =>
    listedIn(`g${index}`, cwds[index % cwds.length]!)
  )
  const answer: Answer = (path) => {
    const url = new URL(path, ORIGIN)
    if (url.pathname !== APP_GROUP.sessions) {
      return Response.json([])
    }
    const start = Number(url.searchParams.get("cursor") ?? 0)
    const end = start + PAGE
    return Response.json({
      sessions: sessions.slice(start, end),
      nextCursor: end < sessions.length ? String(end) : null,
    })
  }
  return { sessions, answer }
}

/** Lets what the store fetched meanwhile land. */
async function landed() {
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0))
  })
}

const rowIds = (container: HTMLElement) =>
  [...container.querySelectorAll(SESSION_ROW)].map((row) => row.getAttribute("data-session-id"))

test("sessions list newest first across projects and mark the held ones", async () => {
  const { store } = sessionsStore(heldAnswer, async () => onePage(NEWEST_FIRST))

  await store.getState().refreshSessions()

  expect(store.getState().listed).toEqual(NEWEST_FIRST)
  expect(store.getState().held).toEqual({ s2: HOLDER_PID })
  const markup = sessionList(store)
  const rows = [...markup.matchAll(/data-session-id="([^"]+)" data-held="(true|false)"/g)].map(
    ([, id, held]) => [id, held]
  )
  expect(rows).toEqual([
    ["s3", "false"],
    ["s2", "true"],
    ["s1", "false"],
  ])
  expect(markup.split(IN_TERMINAL).length - 1).toBe(1)
  expect(markup).not.toContain(SHOW_MORE)
})

const statusOf = (session: string, state: SessionStatus["state"], more = 0, shells?: number): SessionStatus => ({
  session,
  state,
  holder: "server",
  subagents: [],
  more,
  shells,
})
const sectionsOf = (container: HTMLElement) =>
  [...container.querySelectorAll('[data-section]:not([data-section="archived"])')].map((section) => [
    section.getAttribute("data-section"),
    [...section.querySelectorAll(SESSION_ROW)].map((row) => row.getAttribute("data-session-id")),
  ])

/** What a one-line row says after the title of the session `id`: its space and, for a screen reader, its status. */
const endOf = (container: HTMLElement, id: string) =>
  container.querySelector(`${SESSION_ROW}[data-session-id="${id}"] [data-testid="session-space"]`)?.textContent

test("what needs the user lists first, then what works, above the pins, which keep their place while they work, and the rest", async () => {
  const rows = ["idle", "busy", "asks", "failed", "planned", "stalled", "pin"].map((id) => listedIn(id, APP))
  const { store } = sessionsStore(heldAnswer, async () => onePage([...rows.slice(0, 6), { ...rows[6]!, pinned: true }]))
  await store.getState().refreshSessions()
  store.setState({
    statuses: {
      busy: statusOf("busy", "working"),
      asks: statusOf("asks", { blocked: "permission" }),
      failed: statusOf("failed", "error"),
      planned: statusOf("planned", { blocked: "plan" }),
      stalled: statusOf("stalled", { blocked: "provider" }),
      pin: statusOf("pin", "working"),
    },
  })

  const container = mount(store, LISTS)

  expect(sectionsOf(container)).toEqual([
    ["needs", ["asks", "failed", "planned"]],
    ["working", ["busy"]],
    ["pinned", ["pin"]],
    ["recent", ["idle"]],
  ])
  expect(container.querySelector('[data-testid="needs-you-count"]')?.textContent).toBe("4")
  expect(endOf(container, "planned")).toBe(ATTENTION_LABELS.plan)
})

test("a session waiting for a secret lists under what needs the user, with a key and its own word", async () => {
  const { store } = sessionsStore(heldAnswer, async () => onePage([listedIn("idle", APP), listedIn("token", APP)]))
  await store.getState().refreshSessions()
  store.setState({ statuses: { token: statusOf("token", { blocked: "secret" }) } })

  const container = mount(store, LISTS)

  expect(sectionsOf(container)).toEqual([
    ["needs", ["token"]],
    ["recent", ["idle"]],
  ])
  const row = container.querySelector(`${SESSION_ROW}[data-session-id="token"]`)!
  expect(row.getAttribute("data-attention")).toBe("secret")
  expect(endOf(container, "token")).toBe(ATTENTION_LABELS.secret)
  expect(row.querySelector("svg.lucide-key-round")).not.toBeNull()
})

test("working sessions keep their rows while a newer list reorders them, and one that starts working lists first", async () => {
  const rows = ["first", "second", "third"].map((id) => listedIn(id, APP))
  const { store } = sessionsStore(heldAnswer, async () => onePage(rows))
  await store.getState().refreshSessions()
  store.setState({ statuses: { first: statusOf("first", "working"), second: statusOf("second", "working") } })
  const container = mount(store, LISTS)
  const working = () => sectionsOf(container).find(([name]) => name === "working")?.[1]
  expect(working()).toEqual(["first", "second"])

  act(() => store.setState({ listed: [rows[1]!, rows[0]!, rows[2]!] }))
  expect(working()).toEqual(["first", "second"])

  act(() => store.setState({ statuses: { ...store.getState().statuses, third: statusOf("third", "working") } }))
  expect(working()).toEqual(["third", "first", "second"])
})

const shelfOf = (container: HTMLElement, name: string) =>
  container.querySelector<HTMLDetailsElement>(`details[data-section="${name}"]`)!

/** Folds or opens `shelf` as a click on its heading does. */
function setOpen(shelf: HTMLDetailsElement, open: boolean) {
  act(() => {
    shelf.open = open
    shelf.dispatchEvent(new Event("toggle"))
  })
}

/** An idle pinned session, an idle unpinned one, and one that waits on the user. */
async function threeSections() {
  const rows = [listedIn("asks", APP), pinnedIn("pin", APP), listedIn("idle", APP)]
  const { store } = sessionsStore(heldAnswer, async () => onePage(rows))
  await store.getState().refreshSessions()
  store.setState({ statuses: { asks: statusOf("asks", { blocked: "permission" }) } })
  return store
}

test.each(["pinned", "recent"])("the %s section starts open, and stays folded as the user left it", async (name) => {
  const store = await threeSections()
  const first = mount(store, LISTS)
  expect(shelfOf(first, name).open).toBe(true)

  setOpen(shelfOf(first, name), false)

  expect(shelfOf(mount(store, LISTS), name).open).toBe(false)
})

test("the archived section starts folded, lists its sessions only once opened, and stays open as the user left it", async () => {
  const archived = { ...listedIn("old", APP), archivedAt: 1 }
  const listSessions = mock(async (_cursor?: string, only?: boolean) => onePage(only ? [archived] : NEWEST_FIRST))
  const { store } = sessionsStore(heldAnswer, listSessions)
  await store.getState().refreshSessions()
  const first = mount(store, LISTS)
  expect(shelfOf(first, "archived").open).toBe(false)
  expect(listSessions.mock.calls.some(([, only]) => only)).toBe(false)

  setOpen(shelfOf(first, "archived"), true)

  expect(await loaded(first, `details[data-section="archived"] ${SESSION_ROW}[data-session-id="old"]`)).not.toBeNull()
  expect(shelfOf(mount(store, LISTS), "archived").open).toBe(true)
})

test("switching to a session in the folded pinned section opens it", async () => {
  const store = await threeSections()
  const container = mount(store, LISTS)
  setOpen(shelfOf(container, "pinned"), false)

  act(() => store.setState({ activeSessionId: "pin" }))

  expect(shelfOf(container, "pinned").open).toBe(true)
})

test("the open session stays in sight under folded Recent, which shows it once when opened", async () => {
  const store = await threeSections()
  const container = mount(store, LISTS)
  setOpen(shelfOf(container, "recent"), false)
  const rows = () => [...container.querySelectorAll<HTMLElement>(`${SESSION_ROW}[data-session-id="idle"]`)]
  const shown = () => rows().filter((row) => row.closest("details:not([open])") === null)
  expect(shown()).toHaveLength(0)

  act(() => store.setState({ activeSessionId: "idle" }))

  expect(shelfOf(container, "recent").open).toBe(false)
  expect(shown()).toHaveLength(1)
  expect(shown()[0]!.closest("details")).toBeNull()

  setOpen(shelfOf(container, "recent"), true)

  expect(rows()).toHaveLength(1)
  expect(rows()[0]!.closest("details")).toBe(shelfOf(container, "recent"))
})

test("a session that finished unseen lists under Done, between Working and Recent, and Mark all as read moves it to Recent", async () => {
  const rows = [listedIn("busy", APP), listedIn("done", APP), listedIn("idle", APP)]
  const { store } = sessionsStore(heldAnswer, async () => onePage(rows))
  await store.getState().refreshSessions()
  const looked: string[] = []
  store.setState({
    statuses: { busy: statusOf("busy", "working") },
    unseenSessions: { done: true },
    markLooked: (id: string) => void looked.push(id),
  })
  const container = mount(store, LISTS)
  const sections = () => [...container.querySelectorAll<HTMLElement>("[data-section]")].map((section) => section.dataset.section)
  const done = () => container.querySelector('section[data-section="done"]')
  expect(sections()).toEqual(["working", "done", "recent", "archived"])
  expect(done()?.querySelector(`${SESSION_ROW}[data-session-id="done"]`)).not.toBeNull()

  click(container.querySelector('[data-testid="mark-all-read"]'))

  expect(done()).toBeNull()
  expect(looked).toEqual(["done"])
  expect(shelfOf(container, "recent").querySelector(`${SESSION_ROW}[data-session-id="done"]`)).not.toBeNull()
})

test("arrow keys and Shift skip the rows of a folded section", async () => {
  const store = await threeSections()
  const container = mount(store, LISTS)
  const row = (id: string) => container.querySelector<HTMLElement>(`${SESSION_ROW}[data-session-id="${id}"]`)!
  setOpen(shelfOf(container, "pinned"), false)
  row("asks").focus()

  press(row("asks"), "ArrowDown")
  expect(document.activeElement).toBe(row("idle"))

  clickWith(row("asks"), { ctrlKey: true })
  clickWith(row("idle"), { shiftKey: true })
  expect(container.querySelector('[data-testid="selection"]')?.textContent).toContain(selectedLabel(2))
})

test("a session dropped on the folded pinned section's heading moves to the end of the pins, and the section opens", async () => {
  const store = await threeSections()
  const reorderPin = mock(async (_id: string, _before: string | null) => undefined)
  store.setState({ reorderPin })
  const container = mount(store, LISTS)
  const shelf = shelfOf(container, "pinned")
  setOpen(shelf, false)
  const drop = new Event("drop", { bubbles: true, cancelable: true })
  Object.defineProperty(drop, "dataTransfer", { value: { types: [PIN_DRAG_TYPE], getData: () => "pin" } })

  act(() => void shelf.querySelector("summary")!.dispatchEvent(drop))

  expect(reorderPin.mock.calls).toEqual([["pin", null]])
  expect(shelf.open).toBe(true)
})

test.each<[string, string, string | null]>([
  ["ArrowUp", "middle", "first"],
  ["ArrowDown", "first", "last"],
  ["ArrowDown", "middle", null],
])("Alt+Shift+%s moves pin %s before %p", async (key, moved, before) => {
  const pins = ["first", "middle", "last"].map((id, order) => ({ ...listedIn(id, APP), pinned: true, pinOrder: order }))
  const { store } = sessionsStore(heldAnswer, async () => onePage(pins))
  await store.getState().refreshSessions()
  const reorderPin = mock(async (_id: string, _before: string | null) => undefined)
  store.setState({ reorderPin })
  const container = mount(store, LISTS)
  const row = container.querySelector<HTMLElement>(`${SESSION_ROW}[data-session-id="${moved}"]`)!

  act(() => void row.dispatchEvent(new KeyboardEvent("keydown", { key, altKey: true, shiftKey: true, bubbles: true })))

  expect(reorderPin.mock.calls).toEqual([[moved, before]])
})

test("Show more folds away with the recent section", async () => {
  const { answer } = groupedUnderApp(PAST_A_PAGE)
  const { store } = sessionsStore(answer, async () => onePage([]))
  store.setState({ group: APP_GROUP })
  await store.getState().refreshSessions()

  const container = mount(store, LISTS)

  expect(container.querySelector(SHOW_MORE_BUTTON)?.closest("details")).toBe(shelfOf(container, "recent"))
})

test.each<[string, SessionStatus["state"]]>([
  ["needs-you", { blocked: "permission" }],
  ["working", "working"],
])("the %s section stays folded as the user left it", async (name, state) => {
  const { store } = sessionsStore(heldAnswer, async () => onePage([listedIn("busy", APP)]))
  await store.getState().refreshSessions()
  store.setState({ statuses: { busy: statusOf("busy", state) } })
  const toggle = (container: HTMLElement) => container.querySelector(`[data-testid="${name}-toggle"]`)!
  const first = mount(store, LISTS)
  expect([toggle(first).getAttribute("aria-expanded"), rowIds(first)]).toEqual(["true", ["busy"]])

  click(toggle(first))

  const again = mount(store, LISTS)
  expect([toggle(again).getAttribute("aria-expanded"), rowIds(again)]).toEqual(["false", []])
})

test("a working session's spinner takes the colour of the mode its agent works in", async () => {
  const { store } = sessionsStore(heldAnswer, async () => onePage([listedIn("builds", APP), listedIn("plans", DOCS)]))
  await store.getState().refreshSessions()
  store.setState({ statuses: { builds: statusOf("builds", "working"), plans: { ...statusOf("plans", "working"), mode: "plan" } } })

  const container = mount(store, LISTS)

  const spinner = (id: string) => container.querySelector<HTMLElement>(`${SESSION_ROW}[data-session-id="${id}"] [data-testid="status-spinner"]`)!
  expect(spinner("builds").dataset.mode).toBe("build")
  expect(spinner("plans").dataset.mode).toBe("plan")
  expect(spinner("plans").getAttribute("class")).toContain(MODE_TONES.plan)
})

/** The lists in a scroller where every row lies `rowTop` below the top, and how far they scrolled from there. */
function scrollingLists(store: AppStore, rowTop: number, rowHeight = ROW_HEIGHT_PX) {
  const container = mount(store, <div data-testid="scroller" style={{ overflowY: "auto" }}>{LISTS}</div>)
  const list = container.querySelector<HTMLElement>('[data-testid="scroller"]')!
  let scrollTop = 0
  Object.defineProperty(list, "scrollTop", { get: () => scrollTop, set: (value: number) => { scrollTop = value } })
  Object.defineProperty(list, "clientHeight", { value: LIST_BOX.height })
  Object.defineProperty(list, "scrollHeight", { value: LIST_BOX.height + ROW_BELOW_PX + ROW_HEIGHT_PX })
  list.getBoundingClientRect = () => new DOMRect(0, 0, LIST_BOX.width, LIST_BOX.height)
  const rowBox = spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue(new DOMRect(0, rowTop, LIST_BOX.width, rowHeight))
  return { container, scrolled: () => scrollTop, restore: () => rowBox.mockRestore() }
}

test("switching to a session in the folded Working shows its row alone, and the sidebar scrolls as little as it takes to show it", async () => {
  const { store } = sessionsStore(heldAnswer, async () => onePage([listedIn("busy", APP), listedIn("other", APP), listedIn("idle", DOCS)]))
  await store.getState().refreshSessions()
  store.setState({ statuses: { busy: statusOf("busy", "working"), other: statusOf("other", "working") } })
  const { container, scrolled, restore } = scrollingLists(store, LIST_BOX.height + ROW_BELOW_PX)
  click(container.querySelector('[data-testid="working-toggle"]'))

  try {
    act(() => store.setState({ activeSessionId: "busy" }))
    expect(sectionsOf(container)[0]).toEqual(["working", ["busy"]])
    expect(scrolled()).toBe(ROW_BELOW_PX + ROW_HEIGHT_PX)
  } finally {
    restore()
  }
})

test("a session that opens behind what stays at the top of the sidebar scrolls out below it", async () => {
  const { store } = sessionsStore(heldAnswer, async () => onePage([listedIn("behind", APP), listedIn("other", DOCS)]))
  await store.getState().refreshSessions()
  const { container, scrolled, restore } = scrollingLists(store, COVERED_PX - ROW_HEIGHT_PX)
  container.querySelector<HTMLElement>(`${SESSION_ROW}[data-session-id="behind"]`)!.style.scrollMarginTop = `${COVERED_PX}px`

  try {
    act(() => store.setState({ activeSessionId: "behind" }))
    expect(scrolled()).toBe(-ROW_HEIGHT_PX)
  } finally {
    restore()
  }
})

test("a session that opens while its row is hidden leaves the sidebar where it is", async () => {
  const { store } = sessionsStore(heldAnswer, async () => onePage([listedIn("hidden", APP)]))
  await store.getState().refreshSessions()
  const { container, scrolled, restore } = scrollingLists(store, 0, 0)
  container.querySelector<HTMLElement>(`${SESSION_ROW}[data-session-id="hidden"]`)!.style.scrollMarginTop = `${COVERED_PX}px`

  try {
    act(() => store.setState({ activeSessionId: "hidden" }))
    expect(scrolled()).toBe(0)
  } finally {
    restore()
  }
})

const WORKTREE = `${APP}/linked`
const PROJECTS: Project[] = [
  {
    id: "app",
    name: "App",
    root: APP,
    sessions: [],
    worktrees: [{ id: "linked", root: WORKTREE, branch: "feature", main: false, sessions: [] }],
  },
]
const SUBAGENTS = 2
const SHELLS = 3
const PLAN_DONE = 3
const PLAN_TOTAL = 7
const PLAN_ITEMS = Array.from({ length: PLAN_TOTAL }, (_, index) => ({
  text: `step ${index}`,
  status: index < PLAN_DONE ? ("completed" as const) : index === PLAN_DONE ? ("in_progress" as const) : ("pending" as const),
}))
const PLAN_LINE = '[data-testid="session-plan-line"]'
const SUBAGENT_COUNT = '[data-testid="subagent-count"]'
const SHELL_COUNT = '[data-testid="shell-count"]'
const SR_ONLY = ".sr-only"

test("a row says where its session works, what it does in a word, and how many subagents and shells it runs", async () => {
  const { store } = sessionsStore(heldAnswer, async () =>
    onePage([pinnedIn("busy", `${WORKTREE}/src`), pinnedIn("planned", APP), pinnedIn("ending", APP), listedIn("quiet", APP)])
  )
  await store.getState().refreshSessions()
  store.setState({
    projectTree: PROJECTS,
    statuses: {
      busy: statusOf("busy", "working", SUBAGENTS, SHELLS),
      planned: { ...statusOf("planned", "working"), todos: { items: PLAN_ITEMS, first: 0, done: PLAN_DONE, cancelled: 0, total: PLAN_TOTAL } },
      ending: { ...statusOf("ending", "working", 0, 0), stopping: true },
      quiet: statusOf("quiet", "idle"),
    },
  })

  const container = mount(store, LISTS)
  const row = (id: string) => container.querySelector(`${SESSION_ROW}[data-session-id="${id}"]`)!

  expect(row("busy").querySelector('[data-testid="session-place"]')?.textContent).toBe(`App${PLACE_SEPARATOR}feature`)
  expect(row("busy").getAttribute("data-attention")).toBe("working")
  expect(row("busy").querySelector('[data-testid="attention-pill"], [data-testid="session-age"]')).toBeNull()
  expect(row("planned").querySelector('[data-testid="session-plan"]')?.textContent).toBe(planSteps(PLAN_DONE, PLAN_TOTAL))
  expect(row("planned").querySelectorAll('[data-testid="plan-dot"]')).toHaveLength(PLAN_TOTAL)
  expect(row("planned").querySelector('[data-testid="session-age"], [data-testid="attention-pill"]')).toBeNull()
  for (const id of ["busy", "quiet"]) expect(row(id).querySelector(PLAN_LINE)).toBeNull()
  expect(row("busy").querySelector(`${SUBAGENT_COUNT} ${SR_ONLY}`)?.textContent).toBe(subagentsLabel(SUBAGENTS))
  expect(row("busy").querySelector(`${SHELL_COUNT} ${SR_ONLY}`)?.textContent).toBe(shellsLabel(SHELLS))
  for (const id of ["ending", "quiet"]) {
    expect(row(id).querySelector(SUBAGENT_COUNT)).toBeNull()
    expect(row(id).querySelector(SHELL_COUNT)).toBeNull()
  }
  expect(row("ending").querySelector('[data-testid="session-place"]')?.textContent).toBe("App")
  expect(row("ending").querySelector('[data-testid="attention-pill"]')?.textContent).toBe(STOPPING)

  act(() => store.setState({ group: { root: WORKTREE, sessions: APP_GROUP.sessions } }))

  expect(row("busy").querySelector('[data-testid="session-place"]')).toBeNull()
  expect(row("ending").querySelector('[data-testid="session-place"]')?.textContent).toBe("App")
})

const FIRST_PROMPT = "fix the flaky login test"
const LAST_PROMPT = "now run the whole suite"
const MODEL_ID = "anthropic/claude-opus-5-5"

test("a row leaves its prompts and model to its card", () => {
  const row = { ...listedIn("s1", APP), firstPrompt: FIRST_PROMPT, lastPrompt: FIRST_PROMPT, model: MODEL_ID }
  const { store } = sessionsStore(heldAnswer, async () => onePage([row]))
  store.setState({ listed: [row] })

  const text = mount(store, LISTS).querySelector(SESSION_ROW)?.textContent ?? ""

  expect(text).not.toContain(FIRST_PROMPT)
  expect(text).not.toContain("claude-opus-5-5")
})

const RECENT_DIVIDER = '[data-testid="recent-divider"]'
const DAYS_AGO_THIS_WEEK = 4
const DAYS_AGO_OLDER = 30
const MINUTE_MS = 60_000

test("Recent heads each day group its rows span, in their order, and draws no heading for one group", () => {
  const daysAgo = (days: number) => new Date(Date.now() - days * 24 * 60 * 60 * 1000).toISOString()
  const rows = [
    { ...listedIn("today", APP), updatedAt: daysAgo(0) },
    { ...listedIn("week", APP), updatedAt: daysAgo(DAYS_AGO_THIS_WEEK) },
    { ...listedIn("old", APP), updatedAt: daysAgo(DAYS_AGO_OLDER) },
    listedIn("undated", APP),
  ]
  const { store } = sessionsStore(heldAnswer, async () => onePage(rows))
  store.setState({ listed: rows })
  const container = mount(store, LISTS)

  expect([...container.querySelectorAll(RECENT_DIVIDER)].map((divider) => divider.textContent)).toEqual([
    "Today",
    "This week",
    "Older",
  ])
  expect([...container.querySelectorAll<HTMLElement>(SESSION_ROW)].map((row) => row.dataset.sessionId)).toEqual(
    rows.map((row) => row.id)
  )

  act(() => store.setState({ listed: rows.slice(2) }))

  expect(container.querySelector(RECENT_DIVIDER)).toBeNull()
})

test("a minute passing leaves Recent undrawn while its day groups stay the same", () => {
  jest.useFakeTimers()
  const daysAgo = (days: number) => new Date(Date.now() - days * 24 * 60 * 60 * 1000).toISOString()
  const rows = [
    { ...listedIn("week", APP), updatedAt: daysAgo(DAYS_AGO_THIS_WEEK) },
    { ...listedIn("old", APP), updatedAt: daysAgo(DAYS_AGO_OLDER) },
  ]
  const { store } = sessionsStore(heldAnswer, async () => onePage(rows))
  store.setState({ listed: rows })
  let draws = 0
  mount(store, <Profiler id="list" onRender={() => draws++}>{LISTS}</Profiler>)
  draws = 0

  act(() => jest.advanceTimersByTime(MINUTE_MS))

  expect(draws).toBe(0)
})

test("the open row counts its subagents and shells on one line, as every other row does", async () => {
  const { store } = sessionsStore(heldAnswer, async () => onePage([pinnedIn("busy", APP)]))
  await store.getState().refreshSessions()
  store.setState({ statuses: { busy: statusOf("busy", "working", SUBAGENTS, SHELLS) }, activeSessionId: "busy" })

  const container = mount(store, LISTS)
  const item = container.querySelector(SESSION_ROW)!.closest("li")!

  expect(item.querySelector(`${SUBAGENT_COUNT} ${SR_ONLY}`)?.textContent).toBe(subagentsLabel(SUBAGENTS))
  expect(item.querySelector(`${SHELL_COUNT} ${SR_ONLY}`)?.textContent).toBe(shellsLabel(SHELLS))
  expect(item.querySelector("ul")).toBeNull()
})

test("a session whose id an object's prototype answers to is not held", async () => {
  const { store } = sessionsStore(heldAnswer, async () => onePage([listedIn(PROTOTYPE_KEY, APP)]))

  await store.getState().refreshSessions()

  expect(sessionList(store)).toContain(`data-session-id="${PROTOTYPE_KEY}" data-held="false"`)
})

test("picking a row lists every session the server groups under it, below its root and through a link too", async () => {
  const { sessions, answer } = groupedUnderApp(SHOWN_GROUPED)
  const listSessions = mock(async (_cursor?: string) => onePage(NEWEST_FIRST))
  const { store, fetched } = sessionsStore(answer, listSessions)
  await store.getState().refreshSessions()

  store.getState().pickProject(APP_GROUP)
  await landed()

  expect(listSessions.mock.calls).toEqual([[undefined]])
  expect(fetched.filter((path) => path.startsWith(APP_GROUP.sessions))).toEqual([
    APP_GROUP.sessions,
  ])
  expect(store.getState().listed).toEqual(sessions)
  expect(new Set(sessions.map((session) => session.cwd))).toEqual(
    new Set([APP, `${APP}/src`, LINKED_APP])
  )
})

/** The projects that list `APP_GROUP`, as its main checkout. */
const APP_TREE: Project[] = [
  { id: "app", name: "App", root: APP, sessions: [], worktrees: [{ id: "app", root: APP, branch: "main", main: true, sessions: [] }] },
]
const UNLISTED_GROUP: SessionGroup = { root: DOCS, sessions: "/api/n/self/worktrees/docs/sessions" }

test("a page that loads again lists the row picked before it, and every project once that was picked", async () => {
  const storage = browserStorage()
  const { sessions, answer } = groupedUnderApp(SHOWN_GROUPED)
  const load = () => sessionsStore(answer, async () => onePage(NEWEST_FIRST), undefined, storage).store
  load().getState().pickProject(APP_GROUP)

  const again = load()
  await again.getState().refreshSessions()
  expect(again.getState().group).toEqual(APP_GROUP)
  expect(again.getState().listed).toEqual(sessions)

  again.getState().pickProject(null)
  expect(load().getState().group).toBeNull()
})

test.each<[string, Project[], SessionGroup | null]>([
  ["stays picked while its node lists it", APP_TREE, APP_GROUP],
  ["gives way to every project once its node lists it no more", PROJECTS, null],
])("a row picked before the page loaded %s", (_name, tree, group) => {
  const storage = browserStorage()
  storage.setItem(GROUP_KEY, JSON.stringify(APP_GROUP))
  const { store } = sessionsStore(heldAnswer, async () => onePage(NEWEST_FIRST), undefined, storage)

  store.getState().hearProjects(OTHER_NODE, [])
  expect(store.getState().group).toEqual(APP_GROUP)
  store.getState().hearProjects(SELF_NODE, tree)

  expect(store.getState().group).toEqual(group)
  expect(storage.getItem(GROUP_KEY)).toBe(group && JSON.stringify(group))
})

test("a row picked since the page loaded stays picked though its node does not list it", () => {
  const storage = browserStorage()
  storage.setItem(GROUP_KEY, JSON.stringify(APP_GROUP))
  const { store } = sessionsStore(heldAnswer, async () => onePage(NEWEST_FIRST), undefined, storage)

  store.getState().pickProject(UNLISTED_GROUP)
  store.getState().hearProjects(SELF_NODE, APP_TREE)

  expect(store.getState().group).toEqual(UNLISTED_GROUP)
})

test("a tab that loads again lists the row it picked, every project included, and a new tab the row picked last in any", () => {
  const browser = browserStorage()
  const load = (tab: TokenStorage) => sessionsStore(heldAnswer, async () => onePage(NEWEST_FIRST), undefined, browser, tab).store
  const [first, second, third] = [browserStorage(), browserStorage(), browserStorage()]

  load(first).getState().pickProject(APP_GROUP)
  load(second).getState().pickProject(UNLISTED_GROUP)
  expect(load(first).getState().group).toEqual(APP_GROUP)
  expect(load(browserStorage()).getState().group).toEqual(UNLISTED_GROUP)

  load(third).getState().pickProject(null)
  load(first).getState().pickProject(APP_GROUP)
  expect(load(third).getState().group).toBeNull()
})

test("a stored row that is not one lists every project", () => {
  const storage = browserStorage()
  storage.setItem(GROUP_KEY, JSON.stringify({ root: APP }))

  expect(sessionsStore(heldAnswer, async () => onePage(NEWEST_FIRST), undefined, storage).store.getState().group).toBeNull()
})

test("a row with more sessions than a page lists one page, and Show more adds the next of the same row", async () => {
  const { sessions, answer } = groupedUnderApp(PAST_A_PAGE)
  const listSessions = mock(async () => onePage(NEWEST_FIRST))
  const { store, fetched } = sessionsStore(answer, listSessions)
  store.setState({ group: APP_GROUP })
  await store.getState().refreshSessions()
  const container = mount(store, LISTS)
  expect(rowIds(container)).toEqual(sessions.slice(0, PAGE).map((session) => session.id))

  click(container.querySelector(SHOW_MORE_BUTTON))
  await landed()

  expect(listSessions).not.toHaveBeenCalled()
  const asked = fetched.filter((path) => path.startsWith(APP_GROUP.sessions))
  expect(asked).toEqual([
    APP_GROUP.sessions,
    `${APP_GROUP.sessions}?${new URLSearchParams({ cursor: String(PAGE) })}`,
  ])
  expect(rowIds(container)).toEqual(sessions.map((session) => session.id))
  expect(container.querySelector(SHOW_MORE_BUTTON)).toBeNull()
})

test("a list asked for before the latest one, answering after it, changes nothing", async () => {
  const answers: ((page: SessionPage) => void)[] = []
  const { store } = sessionsStore(heldAnswer, () => new Promise((resolve) => answers.push(resolve)))

  const earlier = store.getState().refreshSessions()
  const latest = store.getState().refreshSessions()
  await Promise.resolve()
  answers[1]!(onePage(NEWEST_FIRST))
  await latest
  answers[0]!(onePage([]))
  await earlier

  expect(store.getState().listed).toEqual(NEWEST_FIRST)
})

test("a burst of changes lists the sessions once it settles, and once more for a change told while that list was on its way", async () => {
  const timers: { ms: number; run: () => void }[] = []
  const answers: ((page: SessionPage) => void)[] = []
  const { store } = sessionsStore(
    heldAnswer,
    () => new Promise((resolve) => answers.push(resolve)),
    (run, ms) => {
      timers.push({ ms, run })
      return () => undefined
    }
  )
  store.setState({ listed: [] })

  store.getState().hearSessions(SELF_NODE)
  store.getState().hearSessions(SELF_NODE)
  store.getState().hearSessions(OTHER_NODE)
  expect(timers.map((timer) => timer.ms)).toEqual([SESSIONS_SETTLE_MS])
  timers[0]!.run()
  await landed()
  store.getState().hearSessions(SELF_NODE)
  timers[1]!.run()
  await landed()
  expect(answers).toHaveLength(1)
  answers[0]!(onePage(NEWEST_FIRST))
  await landed()

  expect(answers).toHaveLength(2)
})

test("a change a node tells while a row of another node is picked lists nothing", () => {
  const timers: (() => void)[] = []
  const { store } = sessionsStore(heldAnswer, async () => onePage([]), (run) => {
    timers.push(run)
    return () => undefined
  })
  store.setState({ group: { ...APP_GROUP, node: OTHER_NODE } })

  store.getState().hearSessions(SELF_NODE)

  expect(timers).toEqual([])
})

test("a search that matches nothing says so, within the picked project", async () => {
  const { store, fetched } = sessionsStore(heldAnswer, async () => onePage(NEWEST_FIRST))
  store.setState({ group: APP_GROUP })

  await store.getState().searchSessions(` ${UNMATCHED} `)

  expect(fetched).toEqual([`${SEARCH_PATH}?${new URLSearchParams({ q: UNMATCHED, project: APP })}`])
  expect(store.getState().search).toEqual({ words: UNMATCHED, matches: [], indexing: false, error: null })
  expect(sessionList(store)).toContain(noMatches(UNMATCHED))
})

test("a search the index is still catching up for says so, and asks again until it has caught up", async () => {
  const answers = [{ matches: [], indexing: true }, { matches: [MATCH], indexing: false }]
  const { store, fetched } = sessionsStore(() => Response.json(answers.shift()), async () => onePage([]))
  const shown: string[] = []
  store.subscribe(({ search }) => {
    if (search?.matches?.length === 0) shown.push(sessionList(store))
  })

  await store.getState().searchSessions(UNMATCHED)

  expect(fetched).toEqual(Array(2).fill(`${SEARCH_PATH}?${new URLSearchParams({ q: UNMATCHED })}`))
  expect(shown.some((markup) => markup.includes(INDEXING))).toBe(true)
  expect(shown.some((markup) => markup.includes(noMatches(UNMATCHED)))).toBe(false)
  expect(store.getState().search).toEqual({ words: UNMATCHED, matches: [MATCH], indexing: false, error: null })
})

test("a search the server cannot answer says why", async () => {
  const { store } = sessionsStore(
    () => new Response(SEARCH_FAILED, { status: SERVER_ERROR }),
    async () => onePage([])
  )

  await store.getState().searchSessions(UNMATCHED)

  expect(store.getState().search?.error).toBe(SEARCH_FAILED)
  expect(sessionList(store)).toContain(SEARCH_FAILED)
})

test("a search's matches show under their own label, and clearing it lists again", async () => {
  const { store } = sessionsStore(answering([MATCH]), async () => onePage(NEWEST_FIRST))
  await store.getState().refreshSessions()
  const container = mount(store, LISTS)
  expect(container.querySelector(GROUP_LABEL)).toBeNull()

  await act(() => store.getState().searchSessions("build"))
  expect(container.querySelector(GROUP_LABEL)?.textContent).toBe(SEARCH_LABEL)
  expect(container.querySelector("mark")?.textContent).toBe("build")
  act(() => store.getState().clearSearch())

  expect(store.getState().search).toBeNull()
  expect(container.querySelector(GROUP_LABEL)).toBeNull()
  expect(rowIds(container)).toEqual(["s3", "s2", "s1"])
})

test("clicking a listed session or a search match opens it in the directory it runs in", async () => {
  const { store } = sessionsStore(answering([MATCH]), async () => onePage(NEWEST_FIRST))
  const open = mock((_session: Parameters<ReturnType<AppStore["getState"]>["open"]>[0]) => undefined)
  await store.getState().refreshSessions()
  store.setState({ open })
  const container = mount(store, LISTS)

  click(container.querySelector(`${SESSION_ROW}[data-session-id="s3"]`))
  await act(() => store.getState().searchSessions("build"))
  click(container.querySelector(MATCH_ROW))

  expect(open.mock.calls).toEqual([
    [NEWEST_FIRST[0]!],
    [{ id: MATCH.id, cwd: APP, title: MATCH.title }],
  ])
})

test("a page that holds none of the project's sessions still offers the next one", async () => {
  const { store } = sessionsStore(heldAnswer, async () => ({
    sessions: [],
    nextCursor: String(PAGE),
  }))

  await store.getState().refreshSessions()
  const markup = sessionList(store)

  expect(markup).toContain(SHOW_MORE)
  expect(markup).not.toContain(NO_SESSIONS)
})

test("what needs the user and what works list whatever project is picked, and one no list held is learned once", async () => {
  const { answer } = groupedUnderApp(1)
  let everywhere = NEWEST_FIRST
  const listSessions = mock(async (_cursor?: string) => onePage(everywhere))
  const { store } = sessionsStore(answer, listSessions)
  await store.getState().refreshSessions()
  store.getState().pickProject(APP_GROUP)
  await landed()
  store.setState({
    statuses: {
      s3: statusOf("s3", { blocked: "permission" }),
      s1: statusOf("s1", "working"),
      s2: statusOf("s2", "idle"),
    },
  })

  const container = mount(store, LISTS)

  expect(sectionsOf(container)).toEqual([
    ["needs", ["s3"]],
    ["working", ["s1"]],
    ["recent", ["g0"]],
  ])
  expect(listSessions).toHaveBeenCalledTimes(1)

  everywhere = [listedIn("fresh", DOCS), ...NEWEST_FIRST]
  act(() => store.setState({ statuses: { ...store.getState().statuses, fresh: statusOf("fresh", "error") } }))
  await landed()
  act(() => store.setState({ statuses: { ...store.getState().statuses, fresh: statusOf("fresh", { blocked: "question" }) } }))
  await landed()

  expect(sectionsOf(container)[0]).toEqual(["needs", ["s3", "fresh"]])
  expect(store.getState().known.fresh?.cwd).toBe(DOCS)
  expect(listSessions).toHaveBeenCalledTimes(2)
})

test("a working session no list held yet is asked for again once the list changes", async () => {
  const { answer } = groupedUnderApp(1)
  let everywhere = NEWEST_FIRST
  const listSessions = mock(async (_cursor?: string) => onePage(everywhere))
  const { store } = sessionsStore(answer, listSessions)
  store.getState().pickProject(APP_GROUP)
  await landed()
  store.setState({ statuses: { fresh: statusOf("fresh", "working") } })
  const container = mount(store, LISTS)
  await landed()

  expect(sectionsOf(container)).toEqual([["recent", ["g0"]]])

  everywhere = [listedIn("fresh", DOCS), ...NEWEST_FIRST]
  await act(() => store.getState().refreshSessions())
  await landed()

  expect(sectionsOf(container)).toEqual([
    ["working", ["fresh"]],
    ["recent", ["g0"]],
  ])
  expect(listSessions).toHaveBeenCalledTimes(2)
})

test("a working session of another machine is asked for again once that machine tells of a change, whatever row is picked", async () => {
  const timers: (() => void)[] = []
  const { answer } = groupedUnderApp(1)
  let saved: ListedSession[] = []
  const listSessions = mock(async (_cursor?: string, _archived?: boolean, target?: SocketTarget) => onePage(target?.node === OTHER_NODE ? saved : []))
  const { store } = sessionsStore(answer, listSessions, (run) => {
    timers.push(run)
    return () => undefined
  })
  store.getState().pickProject(APP_GROUP)
  await landed()
  store.setState({ statuses: { fresh: { ...statusOf("fresh", "working"), node: OTHER_NODE } } })
  const container = mount(store, LISTS)
  await landed()
  expect([sectionsOf(container), listSessions.mock.calls.length]).toEqual([[["recent", ["g0"]]], 1])

  saved = [listedIn("fresh", DOCS)]
  store.getState().hearSessions(OTHER_NODE)
  store.getState().hearSessions(OTHER_NODE)
  await act(async () => timers.splice(0).forEach((run) => run()))
  await landed()

  expect([sectionsOf(container), listSessions.mock.calls.length]).toEqual([[["working", ["fresh"]], ["recent", ["g0"]]], 2])
})

test("a session a linked process holds is asked for from its node", async () => {
  const listSessions = mock(async (_cursor?: string, _archived?: boolean, _target?: SocketTarget) =>
    onePage([])
  )
  const { store } = sessionsStore(heldAnswer, listSessions)
  store.setState({
    statuses: {
      remote: { ...statusOf("remote", "working"), node: OTHER_NODE },
      held: {
        ...statusOf("held", "working"),
        held_by: { node: OTHER_NODE, instance: OTHER_INSTANCE, kind: "tui", pid: HOLDER_PID, tenure: 1 },
      },
      local: statusOf("local", "working"),
    },
  })

  await store.getState().learnSessions(["remote", "held", "local"])

  expect(listSessions.mock.calls.map((call) => call[2])).toEqual([{ node: OTHER_NODE }, { node: SELF_NODE }])
})

test("after a reload in a picked row, a working session a linked process holds lists by the title that process gives it", async () => {
  const storage = browserStorage()
  storage.setItem(GROUP_KEY, JSON.stringify(APP_GROUP))
  const { answer } = groupedUnderApp(1)
  const holderPage = [{ ...listedIn("held", DOCS), title: HELD_TITLE }, listedIn("stranger", DOCS)]
  const listSessions = mock(async (_cursor?: string, _archived?: boolean, target?: SocketTarget) =>
    onePage(target ? holderPage : [])
  )
  const { store } = sessionsStore(answer, listSessions, undefined, storage)
  await store.getState().refreshSessions()
  store.setState({
    statuses: {
      held: {
        ...statusOf("held", "working"),
        held_by: { node: OTHER_NODE, instance: OTHER_INSTANCE, kind: "tui", pid: HOLDER_PID, tenure: 1 },
      },
    },
  })

  const container = mount(store, LISTS)
  await landed()

  expect(sectionsOf(container)).toEqual([
    ["working", ["held"]],
    ["recent", ["g0"]],
  ])
  expect(container.querySelector(`${SESSION_ROW}[data-session-id="held"]`)?.textContent).toContain(HELD_TITLE)
  expect(Object.hasOwn(store.getState().known, "stranger")).toBe(false)
})

test("learning a session its holder lists without a title, prompts, or model keeps those known for it", async () => {
  const known: ListedSession = {
    ...listedIn("held", DOCS),
    title: KNOWN_TITLE,
    name: KNOWN_TITLE,
    firstPrompt: FIRST_PROMPT,
    lastPrompt: LAST_PROMPT,
    model: MODEL_ID,
  }
  const { store } = sessionsStore(heldAnswer, async () =>
    onePage([{ ...listedIn("held", DOCS), name: "held", firstPrompt: null, lastPrompt: null }])
  )
  store.setState({ known: { held: known } })

  await store.getState().learnSessions(["held"])

  expect(store.getState().known.held).toEqual(known)
})

test("a row its list gave no title shows the title its open chat was told, not its id", () => {
  const untitled: ListedSession = { ...listedIn("s1", DOCS), name: "s1" }
  const { store } = sessionsStore(heldAnswer, async () => onePage([untitled]))
  store.setState({ listed: [untitled], sessions: { s1: { ...emptySession("s1", DOCS), title: OPEN_TITLE } } })

  const container = mount(store, LISTS)

  expect(container.querySelector(`${SESSION_ROW}[data-session-id="s1"]`)?.textContent).toContain(OPEN_TITLE)
})

/** Answers every change to a session with where it lists now, and keeps
 * the changes asked for. */
function placing() {
  const changes: [string, unknown][] = []
  const answer: Answer = (path, init) => {
    if (init?.method !== "PATCH") return Response.json([])
    const id = decodeURIComponent(path.split("/").at(-1)!)
    const change = JSON.parse(String(init.body)) as { archived?: boolean }
    changes.push([id, change])
    return Response.json({ id, pinned: false, pinOrder: null, archivedAt: change.archived ? 1 : null })
  }
  return { answer, changes }
}

async function listedRows() {
  const { answer, changes } = placing()
  const { store } = sessionsStore(answer, async () => onePage(NEWEST_FIRST))
  await store.getState().refreshSessions()
  const container = mount(store, LISTS)
  const row = (id: string) => container.querySelector<HTMLElement>(`${SESSION_ROW}[data-session-id="${id}"]`)!
  return { store, container, changes, row }
}

/** What matches `selector` once the part of the list that shows it loaded. */
async function loaded(container: HTMLElement, selector: string) {
  for (let turn = 0; turn < LOAD_TURNS && !container.querySelector(selector); turn++) await landed()
  return container.querySelector(selector)
}

function press(element: HTMLElement, key: string) {
  act(() => {
    element.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true }))
  })
}

/** What a mouse sends pressing and releasing its main button over `target`. */
async function mouseClick(target: HTMLElement) {
  const init = { bubbles: true, cancelable: true, button: 0, pointerType: "mouse", isPrimary: true, detail: 1 }
  await act(async () => {
    target.dispatchEvent(new PointerEvent("pointerdown", init))
    target.dispatchEvent(new MouseEvent("mousedown", init))
    target.dispatchEvent(new PointerEvent("pointerup", init))
    target.dispatchEvent(new MouseEvent("mouseup", init))
    target.dispatchEvent(new MouseEvent("click", init))
  })
}

function clickWith(element: HTMLElement, keys: MouseEventInit) {
  act(() => {
    element.dispatchEvent(new MouseEvent("click", { bubbles: true, ...keys }))
  })
}

test.each([
  ["an unpinned row", false],
  ["a pinned row", true],
])("a pointer pressing the actions button of %s opens its menu, also under StrictMode", async (_, pinned) => {
  const { store } = sessionsStore(heldAnswer, async () => onePage(NEWEST_FIRST.map((row) => ({ ...row, pinned: pinned && row.id === "s2" }))))
  await store.getState().refreshSessions()
  const container = mount(store, <StrictMode>{LISTS}</StrictMode>)
  const trigger = container.querySelector<HTMLElement>(`${SESSION_ROW}[data-session-id="s2"]`)!.closest("li")!.querySelector<HTMLElement>(ACTIONS_BUTTON)!

  await mouseClick(trigger)

  expect((await loaded(document.body, MENU))?.textContent ?? "").toContain(ARCHIVE)
})

test("a row keeps its place and its open menu while its session stops working, and moves once the menu closes", async () => {
  const { store } = sessionsStore(heldAnswer, async () => onePage(NEWEST_FIRST))
  await store.getState().refreshSessions()
  store.setState({ statuses: { s2: statusOf("s2", "working") } })
  const container = mount(store, LISTS)
  const row = () => container.querySelector(`${SESSION_ROW}[data-session-id="s2"]`)
  const opened = row()!
  await mouseClick(opened.closest("li")!.querySelector<HTMLElement>(ACTIONS_BUTTON)!)
  const menu = (await loaded(document.body, MENU)) as HTMLElement

  act(() => store.setState({ statuses: { s2: statusOf("s2", "idle") } }))

  expect(sectionsOf(container)).toEqual([["working", ["s2"]], ["recent", ["s3", "s1"]]])
  expect([row(), document.body.querySelector(MENU)]).toEqual([opened, menu])

  press(menu, "Escape")

  expect(document.body.querySelector(MENU)).toBeNull()
  expect(sectionsOf(container)).toEqual([["recent", ["s3", "s2", "s1"]]])
})

test("arrow keys, Home and End move the focus between the rows, and stop at the ends", async () => {
  const { row } = await listedRows()
  row("s3").focus()

  const focused = ["ArrowUp", "ArrowDown", "End", "ArrowDown", "Home"].map((key) => {
    press(document.activeElement as HTMLElement, key)
    return document.activeElement?.getAttribute("data-session-id")
  })

  expect(focused).toEqual(["s3", "s2", "s1", "s1", "s3"])
})

test("the archive key archives the focused row, moves the focus on, and can be undone, and the rename key opens its title", async () => {
  const { container, changes, row } = await listedRows()
  row("s3").focus()

  press(row("s3"), ARCHIVE_KEY)
  await landed()

  expect(changes).toEqual([["s3", { archived: true }]])
  expect(rowIds(container)).toEqual(["s2", "s1"])
  expect(document.activeElement).toBe(row("s2"))

  press(row("s2"), RENAME_KEY)

  const titleInput = (await loaded(container, TITLE_INPUT)) as HTMLElement
  press(titleInput, "Escape")

  expect(document.activeElement).toBe(row("s2"))

  await act(() => undoHistory.undo())

  expect(rowIds(container)).toContain("s3")
})

test("F2 renames the focused row and does nothing in its title, even while a question waits for a side question about it", async () => {
  const { store, container, row } = await listedRows()
  const ask: Ask = { kind: "question", requestId: 1, nativeId: "q", message: "", questions: [WAITING_QUESTION], source: null, subagentId: null }
  act(() => {
    store.setState({ sessions: { ...store.getState().sessions, [SEAT_SESSION]: seatSession([ask]) }, activeSessionId: SEAT_SESSION })
    store.getState().patchControls(SEAT_SESSION, { features: [BTW_CLARIFY_FEATURE] })
  })
  mount(store, <AttentionSeat sessionId={SEAT_SESSION} asks={[ask]} subagents={[]} items={{}} answer={() => undefined} />)
  const pressF2 = (target: HTMLElement) =>
    act(() => void target.dispatchEvent(new KeyboardEvent("keydown", { key: RENAME_KEY, code: RENAME_KEY, bubbles: true, cancelable: true })))
  row("s3").focus()

  pressF2(row("s3"))
  const titleInput = (await loaded(container, TITLE_INPUT)) as HTMLElement
  pressF2(titleInput)

  expect(store.getState().btwOpen).toBeNull()
  expect(container.querySelector(TITLE_INPUT)).toBe(titleInput)
})

test("rows picked with Shift and Mod archive together, and one Undo restores them all", async () => {
  const { container, changes, row } = await listedRows()
  const bar = () => container.querySelector('[data-testid="selection"]')

  clickWith(row("s3"), { ctrlKey: true })
  clickWith(row("s1"), { shiftKey: true })
  expect(bar()?.textContent).toContain(selectedLabel(NEWEST_FIRST.length))
  clickWith(row("s2"), { metaKey: true })
  expect(bar()?.textContent).toContain(selectedLabel(2))

  click(container.querySelector('[data-testid="archive-selected"]'))
  await landed()

  expect(changes).toEqual([
    ["s3", { archived: true }],
    ["s1", { archived: true }],
  ])
  expect(rowIds(container)).toEqual(["s2"])
  expect(bar()).toBeNull()

  await act(() => undoHistory.undo())

  expect(rowIds(container).sort()).toEqual(["s1", "s2", "s3"])
})

test("a click without Shift or Mod opens the session and drops what was picked", async () => {
  const { store, container, row } = await listedRows()
  const open = mock((_session: { id: string }) => undefined)
  store.setState({ open })
  clickWith(row("s3"), { ctrlKey: true })
  expect(open).not.toHaveBeenCalled()

  click(row("s2"))

  expect(open.mock.calls.map(([session]) => session.id)).toEqual(["s2"])
  expect(container.querySelector('[data-testid="selection"]')).toBeNull()
})

test("a middle click opens the session in a new tab", async () => {
  const { store, row } = await listedRows()
  const open = mock((_session: { id: string }, _placement?: ChatPlacement) => undefined)
  act(() => store.setState({ open }))

  act(() => {
    row("s2").dispatchEvent(new MouseEvent("auxclick", { bubbles: true, button: MIDDLE }))
  })

  expect(open.mock.calls.map(([session, placement]) => [session.id, placement])).toEqual([["s2", "tab"]])
})

test.each<[string, ChatPlacement]>([
  [OPEN_IN_CHAT_TAB, "tab"],
  [OPEN_BESIDE, { split: "right", beside: MAIN_GROUP }],
])("the row's menu item %s opens the session there", async (label, placement) => {
  const { store, row } = await listedRows()
  const open = mock((_session: { id: string }, _placement?: ChatPlacement) => undefined)
  act(() => store.setState({ open }))

  act(() => {
    row("s2").dispatchEvent(new MouseEvent("contextmenu", { bubbles: true }))
  })
  await loaded(document.body, MENU_ITEM)
  click([...document.querySelectorAll(MENU_ITEM)].find((element) => element.textContent === label) ?? null)

  expect(open.mock.calls.map(([session, placed]) => [session.id, placed])).toEqual([["s2", placement]])
})

async function openMenu(row: HTMLElement) {
  act(() => {
    row.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true }))
  })
  await loaded(document.body, MENU_ITEM)
  await act(async () => undefined)
}

function menuItem(label: string): HTMLElement | null {
  return [...document.querySelectorAll<HTMLElement>(MENU_ITEM)].find((element) => element.textContent?.startsWith(label)) ?? null
}

test("picked rows delete together from a picked row's menu or the selection bar, each after one confirmation", async () => {
  const { store, container, row } = await listedRows()
  const deleteSessions = mock(async (_rows: ListedSession[]) => undefined)
  act(() => store.setState({ deleteSessions }))
  clickWith(row("s3"), { ctrlKey: true })
  clickWith(row("s1"), { metaKey: true })

  await openMenu(row("s1"))
  click(menuItem(deleteItemLabel(2)))
  click(document.querySelector(CONFIRM_DELETE))
  click(container.querySelector('[data-testid="delete-selected"]'))
  click(document.querySelector(CONFIRM_DELETE))

  expect(deleteSessions.mock.calls.map(([rows]) => rows.map((picked) => picked.id))).toEqual([
    ["s3", "s1"],
    ["s3", "s1"],
  ])
})

test("a row outside the picked ones deletes alone", async () => {
  const { store, row } = await listedRows()
  const deleteSessions = mock(async (_rows: ListedSession[]) => undefined)
  act(() => store.setState({ deleteSessions }))
  clickWith(row("s3"), { ctrlKey: true })
  clickWith(row("s1"), { metaKey: true })

  await openMenu(row("s2"))
  click(menuItem(deleteItemLabel(1)))
  click(document.querySelector(CONFIRM_DELETE))

  expect(deleteSessions.mock.calls.map(([rows]) => rows.map((picked) => picked.id))).toEqual([["s2"]])
})

test("a row's menu lists what its session runs, and each shows it in the chat", async () => {
  const { store, row } = await listedRows()
  const revealInChat = mock((_session: { id: string }, _target: ChatTarget) => undefined)
  const subagent = { id: "tsk_child", name: "explore the parser", started_at_ms: 0 }
  const newest = { call_id: "call-newest", task: "task-newest" }
  act(() => store.setState({ revealInChat, statuses: { s2: { ...statusOf("s2", "working", SUBAGENTS, SHELLS), subagents: [subagent], running_shells: [{ call_id: "call-older" }, newest] } } }))

  await openMenu(row("s2"))
  expect(document.body.textContent).toContain(moreSubagents(SUBAGENTS))
  click(menuItem(subagent.name))
  await openMenu(row("s2"))
  click(menuItem(shellsLabel(SHELLS)))

  expect(revealInChat.mock.calls.map(([session, target]) => [session.id, target])).toEqual([
    ["s2", { kind: "subagent", id: subagent.id }],
    ["s2", { kind: "shell", shell: newest }],
  ])
})

test("a row a terminal holds offers no Delete, and says why", async () => {
  const { store } = sessionsStore(heldAnswer, async () => onePage(NEWEST_FIRST))
  await store.getState().refreshSessions()
  const container = mount(store, LISTS)

  await openMenu(container.querySelector<HTMLElement>(`${SESSION_ROW}[data-session-id="s2"]`)!)
  const item = menuItem(deleteItemLabel(1))

  expect(item?.hasAttribute("data-disabled")).toBe(true)
  expect(item?.textContent).toContain(HELD_IN_TERMINAL)
})

test.each<[string, At[], boolean]>([
  ["a finger resting on a row opens its actions, and the tap it lifts with opens no session", [AT], true],
  ["a finger that scrolls the list opens no actions", [AT, [AT[0], AT[1] + 20]], false],
])("%s", async (_, points, opens) => {
  jest.useFakeTimers()
  const { store, row } = await listedRows()
  const open = mock((_session: { id: string }) => undefined)
  act(() => store.setState({ open }))
  const finger = { target: row("s2") }
  await hold(points, finger)
  await act(async () => jest.advanceTimersByTime(LONG_PRESS_MS))
  await lift(points.at(-1)!, finger)
  await act(async () => jest.runOnlyPendingTimers())

  const menu = document.body.querySelector('[role="menu"]')
  expect(menu !== null).toBe(opens)
  if (opens) {
    expect(menu!.textContent).toContain(ARCHIVE)
    await tap(row("s2"))
    expect(open).not.toHaveBeenCalled()
  }
})

test("a finger resting on a row before its actions loaded opens them once they arrive", async () => {
  jest.useFakeTimers()
  const { store } = sessionsStore(heldAnswer, async () => onePage(NEWEST_FIRST))
  // A module of its own, so its lazy actions have not loaded yet, as on a phone whose sidebar first opens.
  const { SessionRow } = await import(`#web/sessions/session-row?${UNLOADED_ACTIONS}`)
  const container = mount(store, <SessionRow session={listedIn("s2", APP)} />)
  const finger = { target: container.querySelector<HTMLElement>(SESSION_ROW)! }

  await hold([AT], finger)
  await act(async () => jest.advanceTimersByTime(LONG_PRESS_MS))
  await lift(AT, finger)
  jest.useRealTimers()

  expect((await loaded(document.body, MENU))?.textContent ?? "").toContain(ARCHIVE)
})

function Title() {
  return <output>{documentTitle(useOrganized().needs.length)}</output>
}

test("the tab's title counts the sessions that need the user", async () => {
  const { store } = sessionsStore(heldAnswer, async () => onePage(NEWEST_FIRST))
  await store.getState().refreshSessions()
  store.setState({ statuses: { s1: statusOf("s1", { blocked: "permission" }), s2: statusOf("s2", "working") } })

  const container = mount(store, <Title />)
  expect(container.textContent).toBe(ONE_NEEDS)

  act(() => store.setState({ statuses: {} }))
  expect(container.textContent).toBe(APP_TITLE)
})

test("a working session that changes leaves the sections it is not in as they were", async () => {
  const rows = ["busy", "idle", "other"].map((id) => listedIn(id, APP))
  const { store } = sessionsStore(heldAnswer, async () => onePage(rows))
  await store.getState().refreshSessions()
  store.setState({ statuses: { busy: statusOf("busy", "working") } })
  const found: Organized[] = []
  function Probe() {
    found.push(useOrganized())
    return null
  }
  mount(store, <Probe />)
  const before = found.at(-1)!

  act(() => store.setState({ listed: [{ ...rows[0]!, name: "busy again" }, rows[1]!, rows[2]!] }))

  expect(found.at(-1)!.working[0]!.name).toBe("busy again")
  expect(found.at(-1)!.recent).toBe(before.recent)
})

test("a session that starts or stops working leaves the other rows as they were", async () => {
  const { store } = sessionsStore(heldAnswer, async () => onePage(["first", "busy", "last"].map((id) => listedIn(id, APP))))
  await store.getState().refreshSessions()
  const found: Organized[] = []
  function Probe() {
    found.push(useOrganized())
    return null
  }
  mount(store, <Probe />)
  const [first, , last] = found.at(-1)!.recent

  act(() => store.setState({ statuses: { busy: statusOf("busy", "working") } }))
  const { working, recent } = found.at(-1)!
  act(() => store.setState({ statuses: {} }))

  expect(working).toHaveLength(1)
  expect(recent.map((row, at) => row === [first, last][at])).toEqual([true, true])
  expect(found.at(-1)!.recent.map((row, at) => row === [first, working[0], last][at])).toEqual([true, true, true])
})

test.each<[string, SessionGroup | null]>([
  ["while no row is picked", null],
  ["while a project is picked", projectGroup(PROJECTS[0]!)],
])("a status looks up no project and no space again for the rows of other sessions %s", async (_, group) => {
  const { store } = sessionsStore(heldAnswer, async () => onePage(["asks", "busy", "idle"].map((id) => listedIn(id, APP))))
  await store.getState().refreshSessions()
  let looks = 0
  const watched = <T extends object>(value: T): T => new Proxy(value, { get: (target, key) => { looks += 1; return Reflect.get(target, key) as unknown } })
  store.setState({ group, projectTree: PROJECTS.map(watched), spaces: watched(TEST_SPACES), statuses: { asks: statusOf("asks", { blocked: "question" }), busy: statusOf("busy", "working") } })
  mount(store, LISTS)
  expect(looks).toBeGreaterThan(0)
  looks = 0

  act(() => store.setState(({ statuses }) => ({ statuses: { ...statuses, elsewhere: statusOf("elsewhere", "idle") } })))

  expect(looks).toBe(0)
})

test("a known session outside the list that does nothing leaves the active sessions outside it as they were", async () => {
  const { store } = sessionsStore(heldAnswer, async () => onePage([]))
  await store.getState().refreshSessions()
  const elsewhere = listedIn("elsewhere", "/work/other")
  store.setState({ statuses: { elsewhere: statusOf("elsewhere", "working") }, known: { elsewhere } })
  let drawn = 0
  function Probe() {
    drawn++
    useActiveOutside(NOT_LISTED)
    return null
  }
  mount(store, <Probe />)
  const before = drawn

  act(() => store.setState((state) => ({ known: { ...state.known, idle: listedIn("idle", "/work/other") } })))

  expect(drawn).toBe(before)
})
