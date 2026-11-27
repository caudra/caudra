import { afterEach, beforeEach, expect, jest, mock, spyOn, test } from "bun:test"
import { createMemoryHistory, RouterContextProvider } from "@tanstack/react-router"
import { act } from "react"
import { createRoot, type Root } from "react-dom/client"

import { tabId, worktreeKey, type CompareSide, type WorktreeTab } from "@/center/model"
import { TooltipProvider } from "#web/components/ui/tooltip"
import { EVENTS_PATH } from "@/events/stream"
import { SELF_NODE } from "@/lib/node"
import { randomId } from "@/lib/random-id"
import { appRouter } from "#web/router"
import { createAppStore, StoreContext, type AppStore } from "@/store"
import { WORKING_TREE } from "@/workbench/compare"
import { compareSchema, mergeabilitySchema, type Comparison, type CompareQuery, type DiffQuery, type GitRefs, type Mergeability } from "@/workbench/schema"
import { publishWorkbench, retractWorkbench, type HostedWorkbench } from "../../editors"
import { Listings } from "../../listings"
import compareFixture from "../../fixtures/compare.json"
import mergeFixture from "../../fixtures/merge.json"
import { CHECKING, COMMIT_TO_CHECK, PREVIEW_CONFLICT, STILL_CHECKING } from "./banner"
import CompareTab, { DIRECT, OPEN_COMMIT, REFRESH, SINCE_MERGE_BASE, SWAP } from "."
import { RECHECK_MS } from "./use-compare"

const WORKTREE = { node: SELF_NODE, worktree: "w1" }
const KEY = worktreeKey(WORKTREE)
const BRANCHES = compareSchema.parse(compareFixture.branches)
const WORKING = compareSchema.parse(compareFixture.working)
const MERGES = Object.fromEntries(Object.entries(mergeFixture.mergeability).map(([state, answer]) => [state, mergeabilitySchema.parse(answer)])) as Record<Mergeability["state"], Mergeability>
const BASE_ID = BRANCHES.base!.id
const HEAD_ID = BRANCHES.head!.id
const MAIN: CompareSide = { rev: "main" }
const FEATURE: CompareSide = { rev: "feature" }
const TAG = "v1"
const REFS: GitRefs = {
  branches: [{ name: "main", target: BASE_ID }, { name: "feature", target: HEAD_ID }], remotes: [], tags: [{ name: TAG, target: BASE_ID }],
  current: "main", upstream: null, remote_names: [], branch_states: { default: null, branches: [] }, fetched_at: null,
}
const RENAME_TITLE = "left/shared.txt → right/shared.txt"
const CONFLICT_PATH = "hello.txt"
const AHEAD = "1 ahead"
const WIDTH = 400
const FAR_BELOW = 10_000

type CompareTabState = Extract<WorktreeTab, { kind: "compare" }>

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
  jest.useRealTimers()
  mock.restore()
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

type Mount = { base?: CompareSide; head?: CompareSide; direct?: boolean; comparison?: Comparison; merges?: Mergeability[] }

/** Opens a compare tab over a client that answers `comparison`, and each
 * mergeability check with the next of `merges`, the last one from then on. */
async function mount({ base = MAIN, head = FEATURE, direct, comparison = BRANCHES, merges = [MERGES.clean] }: Mount = {}) {
  const store = onlineStore()
  store.getState().openCompare(WORKTREE, base, head, { direct })
  const tab: CompareTabState = { kind: "compare", ...WORKTREE, base, head, ...direct ? { direct: true as const } : {} }
  const client = {
    worktreeId: WORKTREE.worktree,
    compare: mock(async (_query: CompareQuery) => comparison),
    mergeability: mock(async (_base: string, _head: string) => merges[Math.min(client.mergeability.mock.calls.length, merges.length) - 1]!),
    refs: mock(async () => REFS),
    diff: mock(async (query: DiffQuery) => ({ value: { path: query.path, old: "same\n", new: "same\n", binary: false, structure: null }, etag: "" })),
  }
  const workbench = { status: null, listings: new Listings({ "": { entries: [], truncated: false } }), loadChildren: async () => undefined, documents: {}, batch: { sequence: 0, moved: 0, paths: new Set(), git: false, all: false }, settle: async () => undefined }
  publishWorkbench(KEY, { worktree: { id: "w1", root: "/repo" }, client, workbench } as unknown as HostedWorkbench)
  const router = appRouter(createMemoryHistory({ initialEntries: ["/"] }))
  await router.load()
  const container = document.createElement("div")
  document.body.append(container)
  const root = createRoot(container)
  mounted.push(root)
  await act(async () => root.render(
    <RouterContextProvider router={router}>
      <StoreContext.Provider value={store}><TooltipProvider><CompareTab id={tabId(tab)} tab={tab} /></TooltipProvider></StoreContext.Provider>
    </RouterContextProvider>
  ))
  return { store, client }
}

const button = (label: string, within: ParentNode = document) => [...within.querySelectorAll<HTMLButtonElement>("button")].find(element => element.textContent === label || element.getAttribute("aria-label") === label)!
const click = (element: HTMLElement) => act(async () => element.click())
const banner = () => document.querySelector<HTMLElement>('section[aria-label="Mergeability"]')
const bannerText = () => banner()?.querySelector('[role="status"]')?.textContent
const shownCompare = (store: AppStore) => Object.values(store.getState().center.tabs).find(tab => tab.kind === "compare")
const section = (title: string) => document.querySelector<HTMLElement>(`section[aria-label="${title}"]`)!
const option = (label: string) => [...document.querySelectorAll<HTMLElement>('[role="option"]')].find(element => element.textContent?.startsWith(label))!

test("the header names each side with its short commit, and says how far they went apart", async () => {
  const { client } = await mount()

  expect(button("Base: main").textContent).toContain(BASE_ID.slice(0, 7))
  expect(button("Head: feature").textContent).toContain(HEAD_ID.slice(0, 7))
  expect(document.body.textContent).toContain(AHEAD)
  expect(client.compare.mock.calls.map(([query]) => query)).toEqual([{ base: "main", head: "feature", direct: false }])
})

test.each<[string, string, CompareSide, string]>([
  ["a tag on the base", "Base: main", { rev: TAG }, "base"],
  ["the working tree as the head", "Head: feature", {}, "head"],
])("picking %s puts it on that side", async (_, side, picked, role) => {
  const { store } = await mount()
  await click(button(side))
  await click(option(picked.rev ?? WORKING_TREE))

  expect(shownCompare(store)).toEqual({ kind: "compare", ...WORKTREE, base: role === "base" ? picked : MAIN, head: role === "head" ? picked : FEATURE })
})

test("a typed revision no ref names is offered as it stands", async () => {
  const { store } = await mount()
  await click(button("Base: main"))
  const field = document.querySelector<HTMLInputElement>('input[aria-label="Revision"]')!
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(field, BASE_ID)
    field.dispatchEvent(new Event("input", { bubbles: true }))
  })
  await click(option(BASE_ID))

  expect(shownCompare(store)).toMatchObject({ base: { rev: BASE_ID }, head: FEATURE })
})

test("Swap Sides trades the base and the head and keeps how they compare", async () => {
  const { store } = await mount({ direct: true })
  await click(button(SWAP))

  expect(shownCompare(store)).toEqual({ kind: "compare", ...WORKTREE, base: FEATURE, head: MAIN, direct: true })
})

test.each<[string, boolean, string, boolean]>([
  ["Direct compares the sides as they are", false, DIRECT, true],
  ["Since merge base compares from where they met", true, SINCE_MERGE_BASE, false],
])("%s", async (_, direct, choice, chosen) => {
  const { store, client } = await mount({ direct })
  expect(button(choice).getAttribute("aria-pressed")).toBe("false")
  expect(client.compare.mock.calls.map(([query]) => query)).toEqual([{ base: "main", head: "feature", direct }])

  await click(button(choice))
  expect(shownCompare(store)).toEqual({ kind: "compare", ...WORKTREE, base: MAIN, head: FEATURE, ...chosen ? { direct: true } : {} })
})

test.each<[string, Mount, boolean, string | undefined]>([
  ["two revisions check how they merge", {}, true, undefined],
  ["a working tree head asks to commit first", { head: {} }, false, COMMIT_TO_CHECK],
  ["folders say nothing of merging", { base: { ...MAIN, path: "left" }, head: { ...FEATURE, path: "right" } }, false, undefined],
])("%s", async (_, options, checks, text) => {
  const { client } = await mount(options)

  expect(client.mergeability.mock.calls.length).toBe(checks ? 1 : 0)
  if (checks) expect(client.mergeability.mock.calls[0]).toEqual([BASE_ID, HEAD_ID])
  if (text) expect(bannerText()).toBe(text)
  if (!checks && !text) expect(banner()).toBeNull()
})

test("conflicts list each file, and Preview Conflict opens its read-only merge in a tab", async () => {
  const { store } = await mount({ merges: [MERGES.conflicts] })
  const conflicts = MERGES.conflicts as Extract<Mergeability, { state: "conflicts" }>

  expect(banner()!.querySelectorAll('[aria-label="Conflicting files"] li:not([role="note"])').length).toBe(conflicts.files.length)
  await click(button(`${PREVIEW_CONFLICT} in ${CONFLICT_PATH}`))

  const preview = { kind: "merge-preview" as const, ...WORKTREE, path: CONFLICT_PATH, base: BASE_ID, head: HEAD_ID, baseLabel: "main", headLabel: "feature" }
  expect(store.getState().center.tabs[tabId(preview)]).toEqual(preview)
})

test.each<[string, Mergeability[], string]>([
  ["settles", [MERGES.checking, MERGES.clean], "Able to merge. feature merges into main without conflicts."],
  ["is still at work, it says to refresh", [MERGES.checking], STILL_CHECKING],
])("a check the server is still working out asks once more, and when it %s", async (_, merges, settled) => {
  jest.useFakeTimers()
  const { client } = await mount({ merges })
  expect(bannerText()).toBe(CHECKING)

  await act(async () => { jest.advanceTimersByTime(RECHECK_MS) })
  expect(bannerText()).toBe(settled)
  await act(async () => { jest.advanceTimersByTime(RECHECK_MS) })
  expect(client.mergeability).toHaveBeenCalledTimes(2)
})

test("Refresh reads the comparison and its mergeability again", async () => {
  const { client } = await mount()
  await click(button(REFRESH))

  expect(client.compare).toHaveBeenCalledTimes(2)
  expect(client.mergeability).toHaveBeenCalledTimes(2)
})

test("each file's diff is read once it nears the view, across the range the comparison resolved", async () => {
  spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
    return new DOMRect(0, this.matches("section") ? FAR_BELOW : 0, WIDTH, 0)
  })
  const { client } = await mount()
  expect(section(RENAME_TITLE)).not.toBeNull()
  expect(client.diff).not.toHaveBeenCalled()

  await nearAll()

  expect(client.diff.mock.calls.map(([query]) => query)).toContainEqual({ path: "right/shared.txt", from: "left/shared.txt", target: "range", base: BASE_ID, revision: HEAD_ID })
})

test("a working tree compare reads each diff against the working tree, and its changes open with the folders to step through", async () => {
  const { store, client } = await mount({ base: {}, head: { rev: "HEAD" }, comparison: WORKING })
  expect(document.querySelector('[role="tablist"]')).toBeNull()
  await nearAll()
  expect(client.diff.mock.calls.map(([query]) => query)).toContainEqual({ path: "loose.txt", target: "compare", revision: HEAD_ID })

  await click(button("Open Changes", section("loose.txt")))
  const diff = Object.values(store.getState().center.tabs).find(tab => tab.kind === "diff")
  expect(diff).toMatchObject({ path: "loose.txt", target: "compare", revision: HEAD_ID, folders: { base: "", head: "" } })
})

test("Commits lists what the head has, and each opens in a commit tab", async () => {
  const { store } = await mount()
  await click(button(`Commits (${BRANCHES.ahead})`))
  const commit = BRANCHES.commits[0]!

  expect(document.querySelector('[aria-label="Commits"]')!.textContent).toContain(commit.summary)
  await click(button(OPEN_COMMIT))
  const opened = { kind: "commit" as const, ...WORKTREE, id: commit.id }
  expect(store.getState().center.tabs[tabId(opened)]).toEqual(opened)
})
