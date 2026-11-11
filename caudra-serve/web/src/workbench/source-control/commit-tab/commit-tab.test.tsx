import { afterEach, beforeEach, expect, mock, spyOn, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { parseLayout, tabId, worktreeKey } from "@/center/model"
import { TooltipProvider } from "@/components/ui/tooltip"
import { EVENTS_PATH } from "@/events/stream"
import { SELF_NODE } from "@/lib/node"
import { randomId } from "@/lib/random-id"
import { appRouter } from "@/router"
import { createAppStore, StoreContext, type AppStore } from "@/store"
import { publishWorkbench, retractWorkbench, type HostedWorkbench } from "../../editors"
import type { CommitDetail, DiffQuery } from "../../schema"
import { NOT_CLONED } from "../graph-tab/detail"
import CommitTab from "."

const WORKTREE = { node: SELF_NODE, worktree: "w1" }
const KEY = worktreeKey(WORKTREE)
const ID = "c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3"
const PARENT = "c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2c2"
const TAB = { kind: "commit" as const, ...WORKTREE, id: ID }
const PAGE = `https://example.com/team/repo/commit/${ID}`
const SUBJECT = "Fix login"
const BODY = "The session expired a minute early."
const DETAIL: CommitDetail = {
  id: ID,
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
  web_url: PAGE,
  boundary: false,
}
const RENAME_TITLE = "src/old.ts → src/new.ts"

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
  for (const root of mounted.splice(0)) act(() => root.unmount())
  retractWorkbench(KEY)
  document.body.replaceChildren()
  globalThis.IntersectionObserver = native
})

const nearAll = () => act(async () => {
  for (const observer of [...FakeObserver.live]) observer.callback(observer.targets.map(target => ({ target, isIntersecting: true }) as IntersectionObserverEntry), observer as unknown as IntersectionObserver)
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

async function mount(detail = DETAIL) {
  const store = onlineStore()
  store.getState().openCommit(WORKTREE, ID)
  const client = {
    worktreeId: WORKTREE.worktree,
    commitDetail: mock(async (_id: string) => detail),
    diff: mock(async (query: DiffQuery) => ({ value: { path: query.path, old: "same\n", new: "same\n", binary: query.path === "a.ts", structure: null }, etag: "" })),
  }
  const workbench = { status: null, children: { "": { entries: [{ path: "a.ts", kind: "file", symlink: false, bytes: 0 }], truncated: false } }, loadChildren: async () => undefined, documents: {}, batch: { sequence: 0, paths: new Set(), git: false, all: false }, settle: async () => undefined }
  publishWorkbench(KEY, { worktree: { id: "w1", root: "/repo" }, client, workbench } as unknown as HostedWorkbench)
  const router = appRouter(createMemoryHistory({ initialEntries: ["/"] }))
  await router.load()
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}><TooltipProvider><CommitTab id={tabId(TAB)} tab={TAB} /></TooltipProvider></StoreContext.Provider>
    </RouterContextProvider>
  ))
  return { store, client }
}

const header = () => document.querySelector<HTMLElement>('header[aria-label="Commit"]')!
const section = (title: string) => document.querySelector<HTMLElement>(`section[aria-label="${title}"]`)!
const button = (within: HTMLElement, label: string) => [...within.querySelectorAll<HTMLButtonElement>("button")].find(element => element.textContent === label || element.getAttribute("aria-label") === label)!

test("the header shows the message, author, date, hash, parents, refs and totals", async () => {
  await mount()

  const text = header().textContent
  for (const part of [SUBJECT, BODY, "Ada", "<ada@example.invalid>", ID, PARENT.slice(0, 7), "main", "v1", "2 files changed", "+3", "−1", "Open on example.com"]) expect(text).toContain(part)
})

test("each file's diff is read once it nears the view, and a folded file shows none", async () => {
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
  expect(section("a.ts").textContent).toContain("Binary file changed.")
})

test("a parent opens in a commit tab of its own", async () => {
  const { store } = await mount()
  await act(async () => button(header(), `Open parent ${PARENT.slice(0, 7)}`).click())

  const parent = { kind: "commit" as const, ...WORKTREE, id: PARENT }
  expect(store.getState().center.tabs[tabId(parent)]).toEqual(parent)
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
    await act(async () => button(header(), "Open on example.com").click())
    expect(opened).toHaveBeenCalledWith(PAGE, "_blank", "noopener")
  } finally { opened.mockRestore() }
})

test("a commit without a hosted remote has no Open on button", async () => {
  await mount({ ...DETAIL, web_url: null })
  expect(header().textContent).not.toContain("Open on")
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

test("a commit with more files than listed says so", async () => {
  await mount({ ...DETAIL, truncated: true })
  expect(document.querySelector('[role="note"]')!.textContent).toContain("more files than are shown")
})

test("a commit tab is kept with the layout and restored from it", async () => {
  const { store } = await mount()
  const restored = parseLayout(JSON.stringify(store.getState().center))

  expect(restored.tabs[tabId(TAB)]).toEqual(TAB)
})
