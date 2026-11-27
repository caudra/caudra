import { afterEach, beforeEach, expect, mock, spyOn, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { BINARY_CHANGED } from "#web/binary/summary"
import { parseLayout, tabId, worktreeKey } from "@/center/model"
import { stackLabel } from "#web/components/badge-stack"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { EVENTS_PATH } from "@/events/stream"
import { rubberBand } from "#web/lib/edge-swipe"
import { SELF_NODE } from "@/lib/node"
import { randomId } from "@/lib/random-id"
import { appRouter } from "#web/router"
import { ATTENTION_LABELS } from "@/sessions/organization"
import { createAppStore, StoreContext, type AppStore } from "@/store"
import { drag as dragFinger, hold as holdFinger, lift as liftFinger, settled as settledTransform, tap, type At, type Finger } from "#web/test/touch"
import { COMPARE_TITLES } from "../../compare-selection"
import { publishWorkbench, retractWorkbench, type HostedWorkbench } from "../../editors"
import type { CommitDetail, DiffQuery } from "@/workbench/schema"
import { COMPARE_WITH_WORKING_TREE, REFS_NOUN, SHOWN_ONLY, shownNote } from "../graph/row"
import { ACTIVE_SESSIONS, COMMIT_ACTIONS, NOT_CLONED } from "../commit-facts"
import CommitTab from "."
import { Listings } from "../../listings"

const WORKTREE = { node: SELF_NODE, worktree: "w1" }
const KEY = worktreeKey(WORKTREE)
const ID = "c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3"
const PARENT = "c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2"
const CHILD = "c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4c4"
const TAB = { kind: "commit" as const, ...WORKTREE, id: ID }
const PAGE = `https://example.com/team/repo/commit/${ID}`
const SUBJECT = "Fix login"
const BODY = "The session expired a minute early."
const DETAIL: CommitDetail = {
  id: ID,
  origin: null,
  summary: SUBJECT,
  body: BODY,
  author: "Ada",
  email: "ada@example.invalid",
  committed: 1_700_000_000,
  parents: [PARENT],
  refs: [{ kind: "head", name: "main" }, { kind: "tag", name: "v1" }],
  files: [
    { path: "a.ts", status: "M", stats: { additions: 3, deletions: 1 } },
    { path: "src/new.ts", from: "src/old.ts", status: "R", stats: { additions: 0, deletions: 0 } },
  ],
  truncated: false,
  total: 2,
  web_url: PAGE,
  boundary: false,
}
const RENAME_TITLE = "src/old.ts → src/new.ts"
const LOADING = "Loading commit…"
const WIDTH = 400
const FAR_BELOW = 10_000
const ADDED = "+3"
const subjectOf = (id: string) => `Commit ${id.slice(0, 7)}`

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}
globalThis.IS_REACT_ACT_ENVIRONMENT = true

/** Reports every element it watches as near when `nearAll` asks. */
class FakeObserver {
  static live = new Set<FakeObserver>()
  targets: Element[] = []
  callback: IntersectionObserverCallback
  constructor(callback: IntersectionObserverCallback) {
    this.callback = callback
    FakeObserver.live.add(this)
  }
  observe(target: Element) { this.targets.push(target) }
  disconnect() { FakeObserver.live.delete(this) }
}
const native = globalThis.IntersectionObserver
const mounted: Root[] = []

beforeEach(() => {
  FakeObserver.live.clear()
  globalThis.IntersectionObserver = FakeObserver as unknown as typeof IntersectionObserver
})
afterEach(() => {
  mock.restore()
  for (const root of mounted.splice(0)) act(() => root.unmount())
  retractWorkbench(KEY)
  getSelection()?.removeAllRanges()
  document.body.replaceChildren()
  globalThis.IntersectionObserver = native
})

const nearAll = () => act(async () => {
  for (const observer of [...FakeObserver.live]) observer.callback(observer.targets.map(target => ({ target, isIntersecting: true }) as IntersectionObserverEntry), observer as unknown as IntersectionObserver)
})

/** Lays every file section out far below the view, where only the observer can bring it near. */
const farBelow = () => spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
  return new DOMRect(0, this.matches("section") ? FAR_BELOW : 0, WIDTH, 0)
})

function onlineStore(): AppStore {
  const store = createAppStore({
    fetch: async (path) => (path === EVENTS_PATH ? new Promise<Response>(() => undefined) : Response.json([])),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: randomId,
    setTimeout: () => () => undefined,
  })
  store.setState({ connection: "online" })
  return store
}

const graphRow = (id: string) => ({ id, kind: "node", column: 0, color: "current", input: [], output: [] })

async function mount(detail = DETAIL, { focused = true, history = [CHILD, ID, PARENT] } = {}) {
  const store = onlineStore()
  store.getState().openCommit(WORKTREE, ID)
  const client = {
    worktreeId: WORKTREE.worktree,
    commitDetail: mock(async (id: string) => (id === ID ? detail : { ...detail, id, summary: subjectOf(id) })),
    graph: mock(async () => ({ commits: [], next: null, head: null, shallow: false, upstream: null, layout: { rows: history.map(graphRow), max_lanes: 1 } })),
    diff: mock(async (query: DiffQuery) => ({ value: { path: query.path, old: "same\n", new: "same\n", binary: query.path === "a.ts", structure: null }, etag: "" })),
  }
  const workbench = { status: null, listings: new Listings({ "": { entries: [{ path: "a.ts", kind: "file", symlink: false, bytes: 0, ignored: false }], truncated: false } }), loadChildren: async () => undefined, documents: {}, batch: { sequence: 0, moved: 0, paths: new Set(), git: false, all: false }, settle: async () => undefined }
  publishWorkbench(KEY, { worktree: { id: "w1", root: "/repo" }, client, workbench } as unknown as HostedWorkbench)
  const router = appRouter(createMemoryHistory({ initialEntries: ["/"] }))
  await router.load()
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  const show = (tab: typeof TAB) => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}><TooltipProvider><CommitTab key={tab.id} id={tabId(tab)} tab={tab} shown focused={focused} /></TooltipProvider></StoreContext.Provider>
    </RouterContextProvider>
  )
  await act(async () => show(TAB))
  return { store, client, show }
}

const header = () => document.querySelector<HTMLElement>('header[aria-label="Commit"]')!
const section = (title: string) => document.querySelector<HTMLElement>(`section[aria-label="${title}"]`)!
const button = (within: HTMLElement, label: string) => [...within.querySelectorAll<HTMLButtonElement>("button")].find(element => element.textContent === label || element.getAttribute("aria-label") === label)!
/** Opens the header's commit menu and lists its items' names. */
async function commitMenu(): Promise<HTMLElement[]> {
  await act(async () => void button(header(), COMMIT_ACTIONS).dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })))
  return [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')]
}

test("the header shows the message, author, date, hash, parents, refs and totals", async () => {
  await mount()

  const text = header().textContent
  for (const part of [SUBJECT, BODY, "Ada", "<ada@example.invalid>", ID, PARENT.slice(0, 7), "main", "+1", "2 files changed", "+3", "−1"]) expect(text).toContain(part)
  const refs = stackLabel(["main", "v1"], REFS_NOUN)
  await act(async () => header().querySelector<HTMLButtonElement>(`button[aria-label="${refs}"]`)!.click())
  expect([...header().querySelectorAll(`[role="group"][aria-label="${refs}"] [title]`)].map(badge => badge.textContent)).toEqual(["main", "v1"])
  expect((await commitMenu()).map(item => item.textContent)).toEqual(["Open on example.com", "Copy Commit ID", `Open parent ${PARENT.slice(0, 7)}`])
})

test("the header lists the sessions at work on the commit's branches, and a click opens one in a tab of its own", async () => {
  const { store } = await mount()
  expect(header().textContent).not.toContain(ACTIVE_SESSIONS)
  const session = { id: "s1", cwd: "/repo/src", title: "Fix the login flow", name: "s1" }
  const open = mock((_session: object, _placement?: unknown) => {})
  await act(async () => store.setState({
    projectTree: [{ id: "p", root: "/repo", name: "repo", worktrees: [{ id: "w1", root: "/repo", branch: "main", main: true, sessions: [] }], sessions: [] }],
    known: { [session.id]: session },
    statuses: { [session.id]: { session: session.id, state: "working", holder: "server", subagents: [], more: 0 } },
    open,
  }))

  expect(header().textContent).toContain(ACTIVE_SESSIONS)
  const line = [...header().querySelectorAll<HTMLButtonElement>("button")].find(element => element.textContent?.startsWith(session.title))!
  expect(line.textContent).toContain(ATTENTION_LABELS.working)
  await act(async () => line.click())
  expect(open.mock.calls).toEqual([[session, "tab"]])
})

test("each file's diff is read once it nears the view, and a folded file shows none", async () => {
  farBelow()
  const { client } = await mount()
  expect(section("a.ts").textContent).toContain("Modified")
  expect(section(RENAME_TITLE).textContent).toContain("Renamed")
  expect(client.diff).not.toHaveBeenCalled()

  await act(async () => button(section("a.ts"), "a.ts").click())
  await nearAll()

  expect(client.diff.mock.calls.map(([query]) => query)).toEqual([{ path: "src/new.ts", from: "src/old.ts", target: "commit", revision: ID }])
  expect(section(RENAME_TITLE).textContent).toContain("No changes in this file.")
  expect(button(section("a.ts"), "a.ts").getAttribute("aria-expanded")).toBe("false")
  await act(async () => button(section("a.ts"), "a.ts").click())
  expect(section("a.ts").textContent).toContain(BINARY_CHANGED)
})

test("a file far from the view leaves its counts and buttons out of its header until it nears", async () => {
  farBelow()
  await mount()
  expect(button(section("a.ts"), "Open File")).toBeUndefined()
  expect(section("a.ts").textContent).not.toContain(ADDED)

  await nearAll()

  expect(button(section("a.ts"), "Open File")).toBeDefined()
  expect(section("a.ts").textContent).toContain(ADDED)
})

test("a parent opens in a commit tab of its own", async () => {
  const { store } = await mount()
  await act(async () => button(header(), `Open parent ${PARENT.slice(0, 7)}`).click())

  const parent = { kind: "commit" as const, ...WORKTREE, id: PARENT }
  expect(store.getState().center.tabs[tabId(parent)]).toEqual(parent)
})

test("Compare with Working Tree compares what changed since the commit, directly", async () => {
  const { store } = await mount()
  await act(async () => button(header(), COMPARE_WITH_WORKING_TREE).click())

  const compared = { kind: "compare" as const, ...WORKTREE, base: { rev: ID }, head: {}, direct: true as const }
  expect(store.getState().center.tabs[tabId(compared)]).toEqual(compared)
})

test("a parent past a shallow clone's edge is no link and says so", async () => {
  await mount({ ...DETAIL, boundary: true })

  expect(header().querySelector(`button[aria-label="Open parent ${PARENT.slice(0, 7)}"]`)).toBeNull()
  expect(header().textContent).toContain(NOT_CLONED)
})

test("Open on the code host opens the commit's page in a new window", async () => {
  const opened = spyOn(window, "open").mockImplementation(() => null)
  try {
    await mount()
    const [host] = await commitMenu()
    await act(async () => host!.click())
    expect(opened).toHaveBeenCalledWith(PAGE, "_blank", "noopener")
  } finally { opened.mockRestore() }
})

test("the session that made the commit shows in the header and opens in a tab of its own", async () => {
  const origin = { session: "s1", title: "Fix the login flow", cwd: "/repo" }
  const { store } = await mount({ ...DETAIL, origin })
  const open = mock((_session: object, _placement?: unknown) => {})
  await act(async () => store.setState({ open }))

  expect(header().textContent).toContain(`Session${origin.title}`)
  await act(async () => button(header(), `Open session ${origin.title}`).click())
  expect(open.mock.calls).toEqual([[{ id: origin.session, title: origin.title, cwd: origin.cwd }, "tab"]])
})

test("a commit without a hosted remote has no Open on item", async () => {
  await mount({ ...DETAIL, web_url: null })
  expect((await commitMenu()).map(item => item.textContent)).not.toContain("Open on example.com")
})

test("a file opens as it is now, revealed in Files, or as its change in a diff tab", async () => {
  const { store } = await mount()
  expect(button(section(RENAME_TITLE), "Open File").disabled).toBe(true)

  await act(async () => button(section("a.ts"), "Open File").click())
  const file = { kind: "file" as const, ...WORKTREE, path: "a.ts" }
  expect(store.getState().center.tabs[tabId(file)]).toEqual(file)
  expect(store.getState().revealPath[KEY]?.path).toBe("a.ts")

  await act(async () => button(section(RENAME_TITLE), "Open Changes").click())
  const diff = { kind: "diff" as const, ...WORKTREE, path: "src/new.ts", from: "src/old.ts", target: "commit" as const, revision: ID }
  expect(store.getState().center.tabs[tabId(diff)]).toEqual(diff)
})

test("a file's menu selects it at the commit for compare, and compares it with a file selected at another commit", async () => {
  const { store } = await mount()
  const menuItem = (label: string) => [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(element => element.textContent === label)!
  const fileMenu = () => act(async () => { section("a.ts").firstElementChild!.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, clientX: 1, clientY: 1 })) })
  await fileMenu()
  await act(async () => menuItem(COMPARE_TITLES.select).click())
  expect(store.getState().compareSelection).toMatchObject({ rev: ID, path: "a.ts", kind: "file", label: `a.ts (${ID.slice(0, 7)})` })

  await act(async () => store.getState().setCompareSelection({ worktree: WORKTREE, rev: PARENT, path: "a.ts", kind: "file" }))
  await fileMenu()
  await act(async () => menuItem(COMPARE_TITLES.withSelected).click())

  expect(Object.values(store.getState().center.tabs).find(tab => tab.kind === "diff")).toMatchObject({ path: "a.ts", target: "compare", base: PARENT, revision: ID })
})

test("a commit with more files than listed gives the total and says which files it shows", async () => {
  const capped = { ...DETAIL, truncated: true, total: 5 }
  await mount(capped)
  expect(document.querySelector('header[aria-label="Commit"]')!.textContent).toContain("2 of 5 files changed")
  expect(document.querySelector('[role="note"]')!.textContent).toBe(shownNote(capped))
  expect(document.querySelector(`[title="${SHOWN_ONLY}"]`)!.textContent).toBe("+3")
})

test("a commit tab is kept with the layout and restored from it", async () => {
  const { store } = await mount()
  const restored = parseLayout(JSON.stringify(store.getState().center))

  expect(restored.tabs[tabId(TAB)]).toEqual(TAB)
})

const commitTab = (id: string) => ({ ...TAB, id })
const shownCommit = (store: AppStore) => Object.values(store.getState().center.tabs).find(tab => tab.kind === "commit")
const press = (key: string, target: EventTarget = document.body, init: KeyboardEventInit = {}) =>
  act(async () => { target.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...init })) })
test.each([
  ["ArrowRight", "the older", PARENT],
  ["ArrowLeft", "the newer", CHILD],
])("%s shows %s commit in the tab's place", async (key, _, shown) => {
  const { store } = await mount()
  await press(key)

  expect(shownCommit(store)).toEqual(commitTab(shown))
  expect(store.getState().center.tabs[tabId(TAB)]).toBeUndefined()
})

test.each([
  ["while typing in a field", { target: "input" }],
  ["with a modifier", { init: { altKey: true } }],
  ["when another pane has the keyboard", { focused: false }],
])("the arrows step nowhere %s", async (_, { target, init, focused = true }: { target?: string; init?: KeyboardEventInit; focused?: boolean }) => {
  const { store } = await mount(DETAIL, { focused })
  const field = target ? document.body.appendChild(document.createElement(target)) : document.body
  await press("ArrowRight", field, init)

  expect(shownCommit(store)).toEqual(TAB)
})

test("the newest commit has no newer one, and its older one is a click away", async () => {
  const { store } = await mount(DETAIL, { history: [ID, PARENT] })
  expect(button(header(), "Newer Commit (←)").disabled).toBe(true)

  await press("ArrowLeft")
  expect(shownCommit(store)).toEqual(TAB)
  await act(async () => button(header(), "Older Commit (→)").click())
  expect(shownCommit(store)).toEqual(commitTab(PARENT))
})

const Y = 300
const LEFT = [300, 289, 220, 150, 100]
const RIGHT = [100, 111, 180, 250, 300]
const pager = () => document.querySelector<HTMLElement>('[data-testid="commit-pager"]')!
const track = () => pager().firstElementChild as HTMLElement
const peeks = () => [...document.querySelectorAll<HTMLElement>('[data-testid="commit-peek"]')]
const across = (xs: number[]) => xs.map(x => [x, Y] as const)
const translated = (x: number) => `translateX(${x}px)`

type Touching = Partial<Finger>

const onHeader = ({ target = header(), init }: Touching): Finger => ({ target, init })
const hold = (points: At[], touching: Touching = {}) => holdFinger(points, onHeader(touching))
const lift = (point: At, type = "pointerup", touching: Touching = {}) => liftFinger(point, onHeader(touching), type)
const drag = (xs: number[], touching: Touching = {}) => dragFinger(across(xs), onHeader(touching))
const settled = () => settledTransform(track())

async function mountPager(options?: Parameters<typeof mount>[1]) {
  const mounted = await mount(DETAIL, options)
  Object.defineProperty(pager(), "clientWidth", { value: WIDTH })
  return mounted
}

test.each([
  ["left turns to the older", LEFT, -WIDTH, PARENT],
  ["right turns to the newer", RIGHT, WIDTH, CHILD],
])("a drag %s commit once the page slides there", async (_, xs, slid, shown) => {
  const { store } = await mountPager()
  await drag(xs)

  expect(track().style.transform).toBe(translated(slid))
  expect(shownCommit(store)).toEqual(TAB)
  await settled()
  expect(shownCommit(store)).toEqual(commitTab(shown))
})

test("while a finger drags, the neighbours peek in with their headers and files, hidden and inert", async () => {
  await mountPager()
  expect(peeks()).toEqual([])
  await hold(across([300, 289, 250]))

  expect(track().style.transform).toBe(translated(-39))
  const [newer, older] = peeks()
  expect(newer!.textContent).toContain(subjectOf(CHILD))
  expect(older!.textContent).toContain(subjectOf(PARENT))
  expect(older!.textContent).toContain(RENAME_TITLE)
  for (const peek of peeks()) {
    expect(peek.getAttribute("aria-hidden")).toBe("true")
    expect(peek.hasAttribute("inert")).toBe(true)
  }
})

test("a short, slow drag springs back, and the click it ends with does nothing", async () => {
  const { store } = await mountPager()
  await drag([300, 289, 285, 281, 277])
  expect(track().style.transform).toBe("")
  await settled()

  expect(shownCommit(store)).toEqual(TAB)
  expect(peeks()).toEqual([])
  const parent = { kind: "commit" as const, ...WORKTREE, id: PARENT }
  await tap(button(header(), `Open parent ${PARENT.slice(0, 7)}`))
  expect(store.getState().center.tabs[tabId(parent)]).toBeUndefined()
  await tap(button(header(), `Open parent ${PARENT.slice(0, 7)}`))
  expect(store.getState().center.tabs[tabId(parent)]).toEqual(parent)
})

test("a mostly downward move scrolls and never moves the page", async () => {
  const { store } = await mountPager()
  await hold([[300, Y], [302, Y + 20], [150, Y + 30]])
  await lift([150, Y + 30], "pointercancel")

  expect(track().style.transform).toBe("")
  expect(peeks()).toEqual([])
  expect(shownCommit(store)).toEqual(TAB)
})

test("the newest commit stretches toward the newer side and springs back", async () => {
  const { store } = await mountPager({ history: [ID, PARENT] })
  await hold(across([100, 111, 300]))
  expect(track().style.transform).toBe(translated(rubberBand(189, WIDTH)))

  await lift([300, Y])
  expect(track().style.transform).toBe("")
  await settled()
  expect(shownCommit(store)).toEqual(TAB)
})

test.each([
  ["from the screen's edge, the way back", () => ({ xs: [4, 15, 100, 200] })],
  ["on something that scrolls sideways", () => {
    const wide = header().appendChild(document.createElement("div"))
    wide.style.overflowX = "auto"
    Object.defineProperty(wide, "scrollWidth", { value: 800 })
    Object.defineProperty(wide, "clientWidth", { value: 300 })
    return { target: wide }
  }],
  ["while text is selected", () => {
    getSelection()!.selectAllChildren(header())
    return {}
  }],
  ["with a mouse", () => ({ init: { pointerType: "mouse" } })],
])("a drag %s leaves the page alone", async (_, prepare: () => Touching & { xs?: number[] }) => {
  const { store } = await mountPager()
  const { xs = LEFT, ...touching } = prepare()
  await drag(xs, touching)

  expect(track().style.transform).toBe("")
  expect(peeks()).toEqual([])
  expect(shownCommit(store)).toEqual(TAB)
})

test("the commit a page turns to shows at once, read while its neighbour was shown", async () => {
  const { show, client } = await mountPager()
  const read = client.commitDetail.mock.calls.map(([id]) => id)
  expect(read).toContain(CHILD)
  expect(read).toContain(PARENT)
  await drag(LEFT)
  await settled()

  act(() => show(commitTab(PARENT)))
  expect(header().textContent).toContain(subjectOf(PARENT))
  expect(document.body.textContent).not.toContain(LOADING)
  await act(async () => undefined)
})
