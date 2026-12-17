import { afterAll, afterEach, beforeAll, expect, jest, mock, spyOn, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { groupOf, tabId, worktreeKey, type WorktreeTab } from "@/center/model"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { EVENTS_PATH } from "@/events/stream"
import { SELF_NODE } from "@/lib/node"
import { appRouter } from "#web/router"
import { createAppStore, StoreContext, type AppStore } from "@/store"
import { publishWorkbench, retractWorkbench, type HostedWorkbench } from "../../editors"
import type { CommitDetail, GitGraph, GitStatus, GraphQuery } from "@/workbench/schema"
import * as format from "../graph/format"
import { GRAPH_SOURCE_KEY } from "../graph/graph-source"
import { OPEN_COMPARISON, SHOWN_ONLY, shownNote } from "../graph/row"
import { mountSourceControl, unmountAll } from "../testing"
import { COMMIT_ACTIONS, NOT_CLONED } from "../commit-facts"
import { SYNC } from "../toolbar"
import * as detail from "./detail"
import * as table from "./table"
import { newerLabel } from "./table"
import { ROW_HEIGHT } from "../graph/lanes"
import GraphTab, { GO_TO_HEAD, GRAPH_SPLIT } from "."
import { Listings } from "../../listings"

const WORKTREE = { node: SELF_NODE, worktree: "w1" }
const KEY = worktreeKey(WORKTREE)
const TAB: WorktreeTab = { kind: "graph", ...WORKTREE }
const ID = tabId(TAB)
const COMMIT = { body: null, email: "ada@example.invalid", committed: 1_700_000_000, refs: [], boundary: false, remote_only: false }
const C3 = "c3c3c3c3"
const C2 = "c2c2c2c2"
const C1 = "c1c1c1c1"
const COMMITS_PAGE = "https://example.com/team/repo/commit/"
const BODY = "Explains the change.\nSee https://example.invalid/issue/1"
const GRAPH: GitGraph = {
  origins: {},
  commits: [
    { ...COMMIT, id: C3, summary: "Fix login", author: "Ada", parents: [C2], refs: [{ kind: "head", name: "main" }] },
    { ...COMMIT, id: C2, summary: "Add logout", body: BODY, author: "Grace", parents: [C1] },
    { ...COMMIT, id: C1, summary: "Fix typo", author: "Ada", parents: [] },
  ],
  next: null,
  head: C3,
  shallow: false,
  layout: {
    rows: [C3, C2, C1].map((id, index) => ({ id, kind: index === 0 ? "head" : "node", column: 0, color: "current", input: index === 0 ? [] : [{ id, color: "current" }], output: index === 2 ? [] : [{ id: [C2, C1][index]!, color: "current" }] })),
    max_lanes: 1,
  },
  upstream: null,
}
const detailOf = (id: string): CommitDetail => ({
  ...GRAPH.commits.find(commit => commit.id === id)!,
  origin: null,
  files: [{ path: "src/b.ts", status: "M", stats: { additions: 3, deletions: 1 } }, { path: "a.ts", status: "A", stats: { additions: 1, deletions: 0 } }],
  truncated: false,
  total: 2,
  web_url: `${COMMITS_PAGE}${id}`,
})
const TIP = "e1e1e1e1"
const INCOMING: GitGraph = {
  ...GRAPH,
  layout: { ...GRAPH.layout, rows: [{ id: null, kind: "incoming", column: 0, color: "remote", input: [], output: [{ id: C3, color: "current" }] }, ...GRAPH.layout.rows] },
  upstream: { name: "origin/main", tip: TIP, ahead: 0, behind: 1, merge_base: C3 },
}
const COMMAND_OUTPUT = { stdout: "", stderr: "", truncated: false }
const CHANGED: GitStatus = { branch: "main", conflicts: [], staged: [], unstaged: [{ path: "a.ts", status: "M" }], untracked: [], truncated: false, operation: null }
const VIEWPORT_PX = 600
const STORED_SPLIT = `react-resizable-panels:${GRAPH_SPLIT}-horizontal`
const SAVED_COMMITS_SIZE = 70
const clientHeight = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "clientHeight")!
const mounted: Root[] = []
/** Far more changed files than the details pane shows at once. */
const MANY_FILES = 1000
/** Far more commits than the table shows at once. */
const MANY_COMMITS = 200
const SCROLLED_PX = 2000

declare global {
  var IS_REACT_ACT_ENVIRONMENT: boolean
}
globalThis.IS_REACT_ACT_ENVIRONMENT = true

beforeAll(() => { Object.defineProperty(HTMLElement.prototype, "clientHeight", { configurable: true, get: () => VIEWPORT_PX }) })
afterEach(() => {
  jest.useRealTimers()
  for (const root of mounted.splice(0)) act(() => root.unmount())
  unmountAll()
  retractWorkbench(KEY)
  document.body.replaceChildren()
  localStorage.clear()
})
afterAll(() => { Object.defineProperty(HTMLElement.prototype, "clientHeight", clientHeight) })

function onlineStore(): AppStore {
  const store = createAppStore({
    fetch: async (path) => (path === EVENTS_PATH ? new Promise<Response>(() => undefined) : Response.json([])),
    storage: { getItem: () => null, setItem: () => undefined, removeItem: () => undefined },
    openSocket: () => new Promise(() => undefined),
    route: { read: () => null, write: () => undefined },
    schedule: (flush) => queueMicrotask(flush),
    newPromptId: () => crypto.randomUUID(),
    setTimeout: () => () => undefined,
  })
  store.setState({ connection: "online" })
  return store
}

const FIVE_MINUTES = 5 * 60
const MINUTE_MS = 60_000

async function mount(commit?: string, graph: GitGraph | ((query: GraphQuery) => GitGraph) = GRAPH, fetchedAt: number | null = null) {
  const store = onlineStore()
  store.getState().openGraph(WORKTREE, commit)
  const client = {
    worktreeId: WORKTREE.worktree,
    refs: async () => ({ branches: [], remotes: [], tags: [], current: "main", upstream: null, remote_names: [], branch_states: { default: null, branches: [] }, fetched_at: fetchedAt }),
    graph: mock(async (query: GraphQuery) => typeof graph === "function" ? graph(query) : graph),
    commitDetail: mock(async (id: string) => detailOf(id)),
    range: mock(async (_base: string, _head: string) => ({ files: detailOf(C1).files, truncated: false, total: 2 })),
  }
  const workbench = { status: null, listings: new Listings({ "": { entries: [{ path: "a.ts", kind: "file", symlink: false, bytes: 0, ignored: false }], truncated: false } }), loadChildren: async () => undefined, documents: {}, batch: { sequence: 0, moved: 0, paths: new Set(), git: false, all: false }, settle: async () => undefined }
  const publish = (moved: number) => publishWorkbench(KEY, { worktree: { id: "w1", root: "/repo" }, client, workbench: { ...workbench, batch: { ...workbench.batch, moved } } } as unknown as HostedWorkbench)
  publish(0)
  const router = appRouter(createMemoryHistory({ initialEntries: ["/"] }))
  await router.load()
  const container = document.createElement("div")
  document.body.append(container)
  let root = createRoot(container)
  mounted.push(root)
  const render = () => act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}><TooltipProvider><GraphTab id={ID} tab={TAB} /></TooltipProvider></StoreContext.Provider>
    </RouterContextProvider>
  ))
  await render()
  let moved = 0
  const move = () => act(async () => publish(++moved))
  const reopen = async () => {
    act(() => root.unmount())
    mounted.splice(mounted.indexOf(root), 1)
    root = createRoot(container)
    mounted.push(root)
    await render()
  }
  return { store, client, move, reopen }
}

const grid = () => document.querySelector<HTMLElement>('[role="grid"][aria-label="Commits"]')!
const selectedRow = () => grid().querySelector('[role="row"][aria-selected="true"]')?.getAttribute("aria-label") ?? null
const press = (key: string, target: HTMLElement = grid(), shiftKey = false) => act(async () => { target.dispatchEvent(new KeyboardEvent("keydown", { key, shiftKey, bubbles: true })) })
const details = () => document.querySelector<HTMLElement>('[aria-label="Commit details"]')

test("opening the graph again shows the tab already open", () => {
  const store = onlineStore()
  store.getState().openGraph(WORKTREE)
  store.getState().openFile(WORKTREE, "a.ts", { keep: true })
  const opened = Object.keys(store.getState().center.tabs).length
  store.getState().openGraph(WORKTREE, C2)

  expect(Object.keys(store.getState().center.tabs)).toHaveLength(opened)
  expect(store.getState().center.groups.main!.active).toBe(ID)
  expect(store.getState().revealCommit[ID]?.commit).toBe(C2)
})

test("the toolbar tells how long ago the repository last fetched, with the time itself on hover", async () => {
  const fetchedAt = Math.round(Date.now() / 1000) - FIVE_MINUTES
  await mount(undefined, GRAPH, fetchedAt)

  const fetched = [...document.querySelectorAll("span")].find(span => span.textContent === "Fetched 5 minutes ago")
  expect(fetched?.title).toBe(new Date(fetchedAt * 1000).toLocaleString())
})

test("a minute passing redraws the fetched note alone, not the graph", async () => {
  jest.useFakeTimers()
  await mount(undefined, GRAPH, Math.round(Date.now() / 1000) - FIVE_MINUTES)
  const drawn = spyOn(table, "CommitTable")

  act(() => jest.advanceTimersByTime(MINUTE_MS))

  expect([...document.querySelectorAll("span")].some(span => span.textContent === "Fetched 6 minutes ago")).toBe(true)
  expect(drawn).not.toHaveBeenCalled()
  drawn.mockRestore()
})

test("the keyboard moves the selection, and Escape clears it", async () => {
  await mount()
  expect(selectedRow()).toBeNull()

  await press("ArrowDown")
  expect(selectedRow()).toBe("Fix login")
  await press("ArrowDown")
  expect(selectedRow()).toBe("Add logout")
  await press("End")
  expect(selectedRow()).toBe("Fix typo")
  await press("ArrowDown")
  expect(selectedRow()).toBe("Fix typo")
  await press("Home")
  expect(selectedRow()).toBe("Fix login")
  await press("Escape")
  expect(selectedRow()).toBeNull()
})

test("focusing the commits renders only the selected row again", async () => {
  await mount()
  await press("ArrowDown")
  const dated = spyOn(format, "relativeTime")

  await act(async () => grid().focus())

  expect(dated).toHaveBeenCalledTimes(1)
  dated.mockRestore()
})

test("selecting a commit and reading its files hands the rows the same select and activate", async () => {
  const drawn = spyOn(table, "CommitTable")
  await mount()
  const before = drawn.mock.calls.at(-1)![0]

  await act(async () => grid().querySelector<HTMLElement>('[aria-label="Add logout"]')!.click())

  expect(details()!.textContent).toContain("2 files changed")
  const after = drawn.mock.calls.at(-1)![0]
  expect(after.selected).not.toBe(before.selected)
  expect(after.select).toBe(before.select)
  expect(after.activate).toBe(before.activate)
  drawn.mockRestore()
})

test("the details show the message, author, hash, parents and files, and a file opens its commit diff", async () => {
  const { store, client } = await mount()
  await act(async () => grid().querySelector<HTMLElement>('[aria-label="Add logout"]')!.click())

  expect(client.commitDetail).toHaveBeenCalledWith(C2)
  const pane = details()!
  expect(pane.textContent).toContain("Explains the change.")
  expect(pane.querySelector<HTMLAnchorElement>('a[href="https://example.invalid/issue/1"]')).not.toBeNull()
  expect(pane.textContent).toContain("Grace")
  expect(pane.textContent).toContain(C2)
  expect(pane.textContent).toContain("2 files changed")
  expect(pane.textContent).toContain("+4")
  await act(async () => pane.querySelector<HTMLElement>(`[aria-label="Select parent ${C1.slice(0, 7)}"]`)!.click())
  expect(selectedRow()).toBe("Fix typo")

  await act(async () => details()!.querySelector<HTMLElement>('[aria-label="src/b.ts, M"]')!.click())
  const diff = { kind: "diff" as const, ...WORKTREE, path: "src/b.ts", target: "commit" as const, revision: C1 }
  expect(store.getState().center.tabs[tabId(diff)]).toEqual(diff)
})

test("capped details give the total, say which files they show, and mark their line counts as covering those", async () => {
  const { client } = await mount()
  const capped = { ...detailOf(C2), truncated: true, total: 5 }
  client.commitDetail.mockImplementation(async () => capped)
  await act(async () => grid().querySelector<HTMLElement>('[aria-label="Add logout"]')!.click())

  const pane = details()!
  expect(pane.textContent).toContain("2 of 5 files changed")
  expect(pane.querySelector('[role="note"]')!.textContent).toBe(shownNote(capped))
  expect(pane.querySelector(`[title="${SHOWN_ONLY}"]`)!.textContent).toBe("+4")
})

test("a commit with many files draws only the rows in sight of its details", async () => {
  const { client } = await mount()
  const files = Array.from({ length: MANY_FILES }, (_, index) => ({ path: `src/f${index}.ts`, status: "M" as const, stats: { additions: 1, deletions: 0 } }))
  client.commitDetail.mockImplementation(async () => ({ ...detailOf(C2), files, total: MANY_FILES }))
  await act(async () => grid().querySelector<HTMLElement>('[aria-label="Add logout"]')!.click())

  const drawn = details()!.querySelectorAll('[aria-label="Changed files"] [role="listitem"]').length
  expect(drawn).toBeGreaterThan(0)
  expect(drawn).toBeLessThan(MANY_FILES / 10)
})

test("the details' header and footer stay put while the message, facts and files scroll under the file counts", async () => {
  const { client } = await mount()
  const files = Array.from({ length: MANY_FILES }, (_, index) => ({ path: `src/f${index}.ts`, status: "M" as const, stats: { additions: 1, deletions: 0 } }))
  client.commitDetail.mockImplementation(async () => ({ ...detailOf(C2), files, total: MANY_FILES }))
  await act(async () => grid().querySelector<HTMLElement>('[aria-label="Add logout"]')!.click())
  const pane = details()!
  const body = pane.querySelector<HTMLElement>('[data-testid="commit-details-body"]')!
  const bar = body.querySelector<HTMLElement>('[data-testid="commit-files-bar"]')!

  await act(async () => { body.scrollTop = body.scrollHeight; body.dispatchEvent(new Event("scroll")) })

  const [header, scrolled, footer] = pane.children
  expect(scrolled).toBe(body)
  expect(header!.tagName).toBe("HEADER")
  expect(header!.textContent).toContain("Add logout")
  expect(footer!.tagName).toBe("FOOTER")
  expect(footer!.textContent).toBe("View Commit")
  expect(bar.classList).toContain("sticky")
  expect(bar.parentElement!.querySelector(':scope > [aria-label="Changed files"]')).not.toBeNull()
})

test("scrolling the commits draws only the table again, not the details beside it", async () => {
  const ids = Array.from({ length: MANY_COMMITS }, (_, index) => `c${index}`)
  const long: GitGraph = {
    ...GRAPH,
    commits: ids.map((id, index) => ({ ...COMMIT, id, summary: `Change ${index}`, author: "Ada", parents: index + 1 < ids.length ? [ids[index + 1]!] : [] })),
    head: ids[0]!,
    layout: { rows: ids.map((id, index) => ({ id, kind: "node", column: 0, color: "current", input: [{ id, color: "current" }], output: index + 1 < ids.length ? [{ id: ids[index + 1]!, color: "current" }] : [] })), max_lanes: 1 },
  }
  await mount(undefined, long)
  const pane = spyOn(detail, "DetailPane")
  const rows = grid().querySelector<HTMLElement>('[role="rowgroup"]')!

  await act(async () => {
    rows.scrollTop = SCROLLED_PX
    rows.dispatchEvent(new Event("scroll"))
  })

  expect(grid().querySelector(`[aria-label="Change ${MANY_COMMITS / 2}"]`)).not.toBeNull()
  expect(pane).not.toHaveBeenCalled()
  pane.mockRestore()
})

test("a shallow history ends in a notice, and its edge commit's parent reads as not cloned", async () => {
  const [head, edge] = GRAPH.layout.rows
  const shallow: GitGraph = {
    ...GRAPH,
    shallow: true,
    commits: [GRAPH.commits[0]!, { ...GRAPH.commits[1]!, boundary: true }],
    layout: { ...GRAPH.layout, rows: [head!, { ...edge!, output: [] }] },
  }
  await mount(undefined, shallow)

  expect(grid().querySelector('[role="note"]')!.textContent).toContain("History is shallow: older commits were not cloned")
  await act(async () => grid().querySelector<HTMLElement>('[aria-label="Add logout"]')!.click())
  expect(details()!.textContent).toContain(NOT_CLONED)
  expect(details()!.querySelector('[aria-label^="Select parent"]')).toBeNull()
})

test("the sidebar graph's View as List lists the open graph tab's files flat too", async () => {
  const { client } = await mount()
  await act(async () => grid().querySelector<HTMLElement>('[aria-label="Add logout"]')!.click())
  const folders = () => details()!.querySelectorAll('[aria-label="Changed files"] [aria-expanded]')
  expect(folders()).toHaveLength(1)

  await mountSourceControl({ refs: client.refs, graph: client.graph, stashes: async () => ({ stashes: [] }) }, CHANGED)
  const sidebarToggle = [...document.querySelectorAll<HTMLButtonElement>('button[aria-label="View as List"]')].find(button => !details()!.contains(button))!
  await act(async () => sidebarToggle.click())

  expect(folders()).toHaveLength(0)
  expect(details()!.querySelector('[aria-label="View as Tree"]')).not.toBeNull()
})

test("a commit's file in the details opens as it is now, unless the working tree lacks it", async () => {
  const { store } = await mount()
  await act(async () => grid().querySelector<HTMLElement>('[aria-label="Add logout"]')!.click())
  const openFile = (path: string) => details()!.querySelector<HTMLButtonElement>(`button[aria-label="Open File ${path}"]`)!

  expect(openFile("src/b.ts").disabled).toBe(true)
  await act(async () => openFile("a.ts").click())

  const tab = { kind: "file" as const, ...WORKTREE, path: "a.ts" }
  expect(store.getState().center.tabs[tabId(tab)]).toEqual(tab)
  expect(store.getState().revealPath[KEY]?.path).toBe("a.ts")
})

test("Mod+C copies the selected commit's full hash, and Mod+Shift+C its message", async () => {
  const copied: string[] = []
  const clipboard = Object.getOwnPropertyDescriptor(navigator, "clipboard")
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText: async (text: string) => void copied.push(text) } })
  const copy = (key: string, shiftKey: boolean) => act(async () => { grid().dispatchEvent(new KeyboardEvent("keydown", { key, ctrlKey: true, shiftKey, bubbles: true })) })
  try {
    await mount()
    await copy("c", false)
    await press("ArrowDown")
    await press("ArrowDown")
    await copy("c", false)
    await copy("C", true)
  } finally {
    if (clipboard) Object.defineProperty(navigator, "clipboard", clipboard)
    else delete (navigator as { clipboard?: Clipboard }).clipboard
  }

  expect(copied).toEqual([C2, `Add logout\n\n${BODY}`])
})

test("Enter on a selected commit opens its tab", async () => {
  const { store } = await mount()
  await press("ArrowDown")
  await press("Enter")

  const commit = { kind: "commit" as const, ...WORKTREE, id: C3 }
  expect(store.getState().center.tabs[tabId(commit)]).toEqual(commit)
  expect(store.getState().center.groups.main!.active).toBe(tabId(commit))
})

const row = (summary: string) => grid().querySelector<HTMLElement>(`[aria-label="${summary}"]`)!
const mouse = (type: "dblclick" | "auxclick", target: HTMLElement, init: MouseEventInit = {}) => act(async () => { target.dispatchEvent(new MouseEvent(type, { bubbles: true, ...init })) })
const commitId = (id: string) => tabId({ kind: "commit", ...WORKTREE, id })

/** The graph in a pane of its own, left of the one the chat shows in. */
async function besideChat() {
  const mounted = await mount()
  act(() => mounted.store.getState().splitCenterTab(ID, "main", "left"))
  return { ...mounted, graphGroup: groupOf(mounted.store.getState().center, ID)! }
}

test("a double-clicked commit opens as the preview in the pane beside the graph, which keeps the keyboard, and the next replaces it", async () => {
  const { store, graphGroup } = await besideChat()
  await mouse("dblclick", row("Add logout"))
  expect(store.getState().center.groups.main).toMatchObject({ active: commitId(C2), preview: commitId(C2) })
  expect(store.getState().center.activeGroup).toBe(graphGroup)

  await mouse("dblclick", row("Fix typo"))
  expect(store.getState().center.groups.main).toMatchObject({ active: commitId(C1), preview: commitId(C1) })
  expect(store.getState().center.tabs[commitId(C2)]).toBeUndefined()
})

test.each<[string, (target: HTMLElement) => Promise<void>, boolean]>([
  ["Enter keeps it and gives it the keyboard", async target => { await act(async () => target.click()); await press("Enter") }, true],
  ["a middle click keeps it and leaves the keyboard", target => mouse("auxclick", target, { button: 1 }), false],
])("beside the graph, %s", async (_, open, focused) => {
  const { store, graphGroup } = await besideChat()
  await open(row("Fix login"))
  const center = store.getState().center
  expect(center.groups.main).toMatchObject({ active: commitId(C3) })
  expect(center.groups.main!.preview).toBeUndefined()
  expect(center.activeGroup).toBe(focused ? "main" : graphGroup)
})

test("with the graph alone, a double-clicked commit opens in its pane, and with Ctrl in a new pane beside it", async () => {
  const { store } = await mount()
  await mouse("dblclick", row("Add logout"))
  expect(store.getState().center.groups.main).toMatchObject({ active: commitId(C2), preview: commitId(C2) })

  await mouse("dblclick", row("Fix typo"), { ctrlKey: true })
  const center = store.getState().center
  const side = groupOf(center, commitId(C1))!
  expect(side).not.toBe("main")
  expect(center.groups[side]).toEqual({ tabs: [commitId(C1)], active: commitId(C1), recent: [commitId(C1)] })
  expect(center.activeGroup).toBe("main")
})

test("View Commit opens the commit's tab, and Open on the code host opens its page in a new window", async () => {
  const opened = spyOn(window, "open").mockImplementation(() => null)
  try {
    const { store } = await mount()
    await act(async () => grid().querySelector<HTMLElement>('[aria-label="Add logout"]')!.click())
    const button = (label: string) => [...details()!.querySelectorAll("button")].find(button => button.textContent === label || button.getAttribute("aria-label") === label)!

    await act(async () => void button(COMMIT_ACTIONS).dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true })))
    await act(async () => [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(item => item.textContent === "Open on example.com")!.click())
    expect(opened).toHaveBeenCalledWith(`${COMMITS_PAGE}${C2}`, "_blank", "noopener")
    await act(async () => button("View Commit").click())
    const commit = { kind: "commit" as const, ...WORKTREE, id: C2 }
    expect(store.getState().center.tabs[tabId(commit)]).toEqual(commit)
  } finally { opened.mockRestore() }
})

test("the incoming changes list their files, and Open All Changes opens the first across the range", async () => {
  const { store, client } = await mount(undefined, INCOMING)
  await act(async () => grid().querySelector<HTMLElement>('[aria-label="Incoming Changes (origin/main)"]')!.click())

  expect(client.range).toHaveBeenCalledWith(C3, TIP)
  expect(details()!.textContent).toContain("2 files changed")
  await act(async () => [...details()!.querySelectorAll("button")].find(button => button.textContent === "Open All Changes")!.click())

  const diff = { kind: "diff" as const, ...WORKTREE, path: "src/b.ts", target: "range" as const, base: C3, revision: TIP }
  expect(store.getState().center.tabs[tabId(diff)]).toEqual(diff)
})

test("Open Comparison, from the incoming changes' menu or their details, compares the branch with its upstream", async () => {
  const { store } = await mount(undefined, INCOMING)
  const incoming = grid().querySelector<HTMLElement>('[aria-label="Incoming Changes (origin/main)"]')!
  const compared = { kind: "compare" as const, ...WORKTREE, base: { rev: "main" }, head: { rev: INCOMING.upstream!.name } }
  await act(async () => { incoming.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, clientX: 1, clientY: 1 })) })
  await act(async () => [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(item => item.textContent === OPEN_COMPARISON)!.click())
  expect(store.getState().center.tabs[tabId(compared)]).toEqual(compared)

  await act(async () => store.getState().dropCenterTab(tabId(compared)))
  await act(async () => incoming.click())
  await act(async () => details()!.querySelector<HTMLButtonElement>(`button[aria-label="${OPEN_COMPARISON}"]`)!.click())
  expect(store.getState().center.tabs[tabId(compared)]).toEqual(compared)
})

test("a search selects the first match, counts the matches, and Enter and Shift+Enter step through them", async () => {
  await mount()
  const box = document.querySelector<HTMLInputElement>('input[aria-label="Search commits"]')!
  const type = (text: string) => act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(box, text)
    box.dispatchEvent(new Event("input", { bubbles: true }))
  })
  const counter = () => box.closest("div")!.parentElement!.querySelector('[role="status"]')!.textContent

  await type("fix")
  expect(selectedRow()).toBe("Fix login")
  expect(counter()).toBe("1 of 2")
  expect(grid().querySelectorAll("mark")).toHaveLength(2)
  await press("Enter", box)
  expect(selectedRow()).toBe("Fix typo")
  await press("Enter", box)
  expect(selectedRow()).toBe("Fix login")
  await press("Enter", box, true)
  expect(selectedRow()).toBe("Fix typo")

  await type("nothing like it")
  expect(counter()).toBe("No results")
  expect(box.getAttribute("aria-invalid")).toBe("true")
})

test("the split between the commits and the details comes back as it was saved", async () => {
  localStorage.setItem(STORED_SPLIT, JSON.stringify({ commits: SAVED_COMMITS_SIZE, details: 100 - SAVED_COMMITS_SIZE }))
  await mount()

  expect(document.querySelector<HTMLElement>('[data-panel][id="commits"]')!.style.flexGrow).toBe(String(SAVED_COMMITS_SIZE))
})

test("opening the graph at a commit selects it", async () => {
  await mount(C1)

  expect(selectedRow()).toBe("Fix typo")
})

test("a Git operation the tab starts holds the Source Control panel of the same worktree until it ends", async () => {
  const { client } = await mount()
  const fetched = Promise.withResolvers<typeof COMMAND_OUTPUT>()
  Object.assign(client, { fetchRemote: () => fetched.promise })
  await act(async () => { document.querySelector(`[aria-label="${SYNC}"]`)!.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true, button: 0, pointerType: "mouse" })) })
  await act(async () => [...document.querySelectorAll<HTMLElement>('[role="menuitem"]')].find(item => item.textContent === "Fetch")!.click())
  const panelClient = { refs: client.refs, graph: () => new Promise(() => undefined), stashes: async () => ({ stashes: [] }), stage: mock(async () => undefined) }
  await mountSourceControl(panelClient, CHANGED)
  const running = () => [...document.querySelectorAll('[role="status"]')].filter(status => status.textContent === "Fetch…")
  const stage = () => document.querySelector<HTMLButtonElement>('button[aria-label="Stage a.ts"]')!

  expect(running()).toHaveLength(2)
  expect(stage().disabled).toBe(true)
  await act(async () => fetched.resolve(COMMAND_OUTPUT))
  expect(running()).toHaveLength(0)
  expect(stage().disabled).toBe(false)
})

const REMOTE_WORK = "a0a0a0a0"
const EVERY_BRANCH: GitGraph = {
  ...GRAPH,
  commits: [{ ...COMMIT, id: REMOTE_WORK, summary: "Remote work", author: "Ada", parents: [C3], remote_only: true }, ...GRAPH.commits],
  layout: { ...GRAPH.layout, rows: [{ id: REMOTE_WORK, kind: "node", column: 0, color: "remote", input: [], output: [{ id: C3, color: "remote" }] }, ...GRAPH.layout.rows] },
}

test.each<[string, GraphQuery]>([
  ["local branches", { source: "local" }],
  ["every branch but a hidden remote's", { source: "all", hide_remotes: ["origin"] }],
])("a commit the %s leave out shows under every branch, and the chosen filter stays stored", async (_, chosen) => {
  const stored = JSON.stringify([[KEY, chosen]])
  localStorage.setItem(GRAPH_SOURCE_KEY, stored)
  const { client } = await mount(REMOTE_WORK, query => query.source === "all" && !query.hide_remotes?.length ? EVERY_BRANCH : GRAPH)
  await act(() => new Promise<void>(resolve => setTimeout(resolve, 0)))

  expect(client.graph.mock.calls[0]![0]).toMatchObject(chosen)
  expect(client.graph.mock.calls.at(-1)![0]).toMatchObject({ source: "all" })
  expect(selectedRow()).toBe("Remote work")
  expect(localStorage.getItem(GRAPH_SOURCE_KEY)).toBe(stored)
})

const chain = (ids: string[]): GitGraph => ({
  ...GRAPH,
  commits: ids.map((id, index) => ({ ...COMMIT, id, summary: `Change ${id}`, author: "Ada", parents: index + 1 < ids.length ? [ids[index + 1]!] : [] })),
  head: ids[0]!,
  layout: { rows: ids.map((id, index) => ({ id, kind: "node", column: 0, color: "current", input: [{ id, color: "current" }], output: index + 1 < ids.length ? [{ id: ids[index + 1]!, color: "current" }] : [] })), max_lanes: 1 },
})
const OLDER = Array.from({ length: MANY_COMMITS }, (_, index) => `c${index}`)
const ARRIVED = ["n1", "n0"]
const FOUND = 150
const rowgroup = () => grid().querySelector<HTMLElement>('[role="rowgroup"]')!
const jump = () => [...document.querySelectorAll<HTMLButtonElement>("button")].find(button => button.textContent === newerLabel(ARRIVED.length))

async function arriving() {
  let ids = OLDER
  const mounted = await mount(undefined, () => chain(ids))
  return { ...mounted, arrive: () => { ids = [...ARRIVED, ...OLDER] } }
}

test("scrolled into older commits, new ones hold the rows in view still and offer a jump back to the newest", async () => {
  const { move, arrive } = await arriving()
  await act(async () => { rowgroup().scrollTop = SCROLLED_PX; rowgroup().dispatchEvent(new Event("scroll")) })

  arrive()
  await move()

  expect(rowgroup().scrollTop).toBe(SCROLLED_PX + ARRIVED.length * ROW_HEIGHT)
  await act(async () => jump()!.click())
  expect(rowgroup().scrollTop).toBe(0)
  expect(jump()).toBeUndefined()
  expect(document.activeElement).toBe(grid())
})

test("at the newest commit, new ones show at the top without a jump", async () => {
  const { move, arrive } = await arriving()

  arrive()
  await move()

  expect(rowgroup().scrollTop).toBe(0)
  expect(grid().querySelector('[role="row"][aria-rowindex="2"]')!.getAttribute("aria-label")).toBe(`Change ${ARRIVED[0]}`)
  expect(jump()).toBeUndefined()
})

test("a graph tab opened again in the same page keeps its selection, search and place, and reads its rows again", async () => {
  const { client, reopen } = await mount(undefined, chain(OLDER))
  const box = () => document.querySelector<HTMLInputElement>('input[aria-label="Search commits"]')!
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(box(), `Change c${FOUND}`)
    box().dispatchEvent(new Event("input", { bubbles: true }))
  })
  const place = FOUND * ROW_HEIGHT - ROW_HEIGHT / 2
  await act(async () => { rowgroup().scrollTop = place; rowgroup().dispatchEvent(new Event("scroll")) })
  client.graph.mockClear()

  await reopen()
  await act(async () => { rowgroup().dispatchEvent(new Event("scroll")) })

  expect(box().value).toBe(`Change c${FOUND}`)
  expect(selectedRow()).toBe(`Change c${FOUND}`)
  expect(rowgroup().scrollTop).toBe(place)
  expect(client.graph).toHaveBeenCalledTimes(1)
})

test("the branch checked out names the way to its commit", async () => {
  await mount()
  const head = document.querySelector<HTMLButtonElement>(`button[aria-label="${GO_TO_HEAD}: main"]`)!
  await act(async () => head.click())

  expect(head.textContent).toBe("main")
  expect(selectedRow()).toBe("Fix login")
})
